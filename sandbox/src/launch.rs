use std::env;
use std::ffi::{OsStr, OsString, c_void};
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::mem::size_of_val;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::Win32::Foundation::{GENERIC_ALL, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Security::{
    ACL, ACL_REVISION, AddAccessAllowedAce, AllocateAndInitializeSid, CreateRestrictedToken,
    DISABLE_MAX_PRIVILEGE, FreeSid, GetTokenInformation, InitializeAcl, PSID,
    SID_IDENTIFIER_AUTHORITY, SetTokenInformation, TOKEN_ALL_ACCESS, TOKEN_ASSIGN_PRIMARY,
    TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE, TOKEN_QUERY, TOKEN_USER, TokenDefaultDacl, TokenUser,
};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
    JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::SystemServices::SECURITY_APP_PACKAGE_BASE_RID;
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, DETACHED_PROCESS,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    OpenProcessToken, PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, PROCESS_INFORMATION, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

/// What a process may not do. Everything is on, except for tests.
#[derive(Clone, Copy, Debug)]
pub struct Policy {
    /// Without this only the job holds the process. For Wine, which has nothing else.
    pub confined: bool,
    /// Without this it could use what Windows lets every app read, most of which it has no use
    /// for. Needs Windows 10.
    pub less_privileged: bool,
    /// Switches off the part of the kernel that draws windows, from the start.
    pub no_window_system: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            confined: true,
            less_privileged: true,
            no_window_system: true,
        }
    }
}

impl Policy {
    /// For a process with the decoders of the system. It finds them in the registry, and uses the
    /// graphics card, which is reached through the same part of the kernel that draws windows. This
    /// is what Windows gives to a video player from its store, without any capability: no network,
    /// none of the user's files.
    pub fn for_decoders() -> Self {
        Self {
            confined: true,
            less_privileged: false,
            no_window_system: false,
        }
    }
}

impl Policy {
    /// For the process with WebGL. It finds the driver of the graphics card in the registry, and
    /// talks to it through the part of the kernel that also draws windows.
    pub fn for_graphics() -> Self {
        Self::for_decoders()
    }

    /// For the process that reads what servers send. It finds out from the registry how to use a
    /// socket that it is given. Without any capability, it cannot connect one to anything.
    pub fn for_network() -> Self {
        Self {
            confined: true,
            less_privileged: false,
            no_window_system: true,
        }
    }
}

// From winbase.h. All of them are ALWAYS_ON.
const DEP: u64 = 1;
const HEAP_TERMINATE: u64 = 1 << 12;
const BOTTOM_UP_ASLR: u64 = 1 << 16;
const HIGH_ENTROPY_ASLR: u64 = 1 << 20;
const STRICT_HANDLE_CHECKS: u64 = 1 << 24;
const WIN32K_SYSTEM_CALL_DISABLE: u64 = 1 << 28;
const EXTENSION_POINT_DISABLE: u64 = 1 << 32;
const FONT_DISABLE: u64 = 1 << 48;
const IMAGE_LOAD_NO_REMOTE: u64 = 1 << 52;
const IMAGE_LOAD_NO_LOW_LABEL: u64 = 1 << 56;
const IMAGE_LOAD_PREFER_SYSTEM32: u64 = 1 << 60;

/// `PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT`
const OPT_OUT_OF_ALL_PACKAGES: u32 = 1;

/// A process in the sandbox. It ends when this is dropped.
pub struct Child {
    process: OwnedHandle,
    /// Windows ends the process with the last handle to its job.
    job: OwnedHandle,
    id: u32,
}

impl Child {
    pub fn id(&self) -> u32 {
        self.id
    }

    /// A handle with all rights.
    pub fn process(&self) -> &OwnedHandle {
        &self.process
    }

    /// Waits until the process has ended, and returns its exit code.
    pub fn wait(&self) -> io::Result<u32> {
        let process = self.process.as_raw_handle();
        let mut code = 0;
        // SAFETY: the handle is open.
        unsafe {
            if WaitForSingleObject(process, INFINITE) != WAIT_OBJECT_0 {
                return Err(io::Error::last_os_error());
            }
            check(GetExitCodeProcess(process, &mut code))?;
        }
        Ok(code)
    }

    pub fn end(&self) {
        // SAFETY: the handle is open. A process that has already ended is fine.
        unsafe { TerminateProcess(self.process.as_raw_handle(), 1) };
    }
}

/// Starts `program`. It inherits the handles in `inherited`, which must be inheritable, and no
/// others. `prepare` is called before its first instruction; if it fails, the process never runs.
pub fn spawn(
    program: &Path,
    arguments: &[&str],
    environment: &[(OsString, OsString)],
    inherited: &[RawHandle],
    error_output: Option<RawHandle>,
    policy: Policy,
    prepare: impl FnOnce(&OwnedHandle) -> io::Result<()>,
) -> io::Result<Child> {
    let token = policy
        .confined
        .then(|| token_for(&Identity::random()?))
        .transpose()?;
    let job = new_job()?;

    let mut handles: Vec<HANDLE> = inherited.to_vec();
    if let Some(handle) = error_output.filter(|handle| !handles.contains(handle)) {
        handles.push(handle);
    }
    let mut mitigations = DEP
        | HEAP_TERMINATE
        | BOTTOM_UP_ASLR
        | HIGH_ENTROPY_ASLR
        | STRICT_HANDLE_CHECKS
        | EXTENSION_POINT_DISABLE
        | FONT_DISABLE
        | IMAGE_LOAD_NO_REMOTE
        | IMAGE_LOAD_NO_LOW_LABEL
        | IMAGE_LOAD_PREFER_SYSTEM32;
    if policy.no_window_system {
        mitigations |= WIN32K_SYSTEM_CALL_DISABLE;
    }
    let mut packages = OPT_OUT_OF_ALL_PACKAGES;
    let mut jobs = [job.as_raw_handle()];

    let mut attributes = Attributes::new(4)?;
    // SAFETY: the values have the types that Windows expects for these attributes, and are
    // neither moved nor dropped before the process has started.
    unsafe {
        // From its first moment on, so that it never outlives a browser that ends right now.
        attributes.set(
            PROC_THREAD_ATTRIBUTE_JOB_LIST,
            (&raw mut jobs).cast(),
            size_of_val(&jobs),
        )?;
        if policy.confined {
            attributes.set(
                PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
                (&raw mut mitigations).cast(),
                size_of_val(&mitigations),
            )?;
        }
        if !handles.is_empty() {
            attributes.set(
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                handles.as_mut_ptr().cast(),
                size_of_val(&handles[..]),
            )?;
        }
        if policy.confined && policy.less_privileged {
            attributes.set(
                PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
                (&raw mut packages).cast(),
                size_of_val(&packages),
            )?;
        }
    }

    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of_val(&startup) as u32;
    startup.lpAttributeList = attributes.list();
    if let Some(handle) = error_output {
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdError = handle;
        startup.StartupInfo.hStdOutput = handle;
    }
    let windows = PathBuf::from(env::var_os("SystemRoot").unwrap_or("C:\\Windows".into()));
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: all strings end with a zero, and everything lives until the call returns.
    check(unsafe {
        CreateProcessAsUserW(
            token
                .as_ref()
                .map_or(ptr::null_mut(), |token| token.as_raw_handle()),
            wide(program.as_os_str()).as_ptr(),
            wide(&command_line(program, arguments)).as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            i32::from(!handles.is_empty()),
            CREATE_SUSPENDED
                | CREATE_UNICODE_ENVIRONMENT
                | DETACHED_PROCESS
                | EXTENDED_STARTUPINFO_PRESENT,
            environment_block(environment, &windows).as_ptr().cast(),
            wide(windows.as_os_str()).as_ptr(),
            &startup.StartupInfo,
            &mut process,
        )
    })?;
    // SAFETY: the call succeeded, so these are ours.
    let (child, thread) = unsafe {
        (
            Child {
                process: OwnedHandle::from_raw_handle(process.hProcess),
                job,
                id: process.dwProcessId,
            },
            OwnedHandle::from_raw_handle(process.hThread),
        )
    };
    let started = child.check_confined().and_then(|()| {
        prepare(&child.process)?;
        // SAFETY: the handle is open.
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    });
    if let Err(error) = started {
        // It has not run yet.
        child.end();
        return Err(error);
    }
    Ok(child)
}

impl Child {
    /// Fails if Windows has not put it into its job.
    fn check_confined(&self) -> io::Result<()> {
        let mut is_inside = 0;
        // SAFETY: both handles are open.
        check(unsafe {
            IsProcessInJob(
                self.process.as_raw_handle(),
                self.job.as_raw_handle(),
                &mut is_inside,
            )
        })?;
        if is_inside == 0 {
            return Err(io::Error::other("the process is not in its job"));
        }
        Ok(())
    }
}

/// The identity of an app container.
///
/// Each process has its own, a random one, as processes with the same could open each other. It is
/// not registered with Windows, which would give it a folder and a part of the registry to write
/// to. Windows refuses to start a process in such a container the usual way (error 2), so the
/// token is made by hand.
struct Identity(PSID);

impl Identity {
    fn random() -> io::Result<Self> {
        let authority = SID_IDENTIFIER_AUTHORITY {
            Value: [0, 0, 0, 0, 0, 15],
        };
        // The standard library seeds this from the random numbers of the system.
        let random = [(); 4].map(|()| RandomState::new().hash_one(0_u8));
        let [a, b, c, d] = random.map(|number| [number as u32, (number >> 32) as u32]);
        let mut sid = ptr::null_mut();
        // SAFETY: `sid` is only used if the call succeeds.
        check(unsafe {
            AllocateAndInitializeSid(
                &authority,
                8,
                SECURITY_APP_PACKAGE_BASE_RID as u32,
                a[0],
                a[1],
                b[0],
                b[1],
                c[0],
                c[1],
                d[0],
                &mut sid,
            )
        })?;
        Ok(Self(sid))
    }
}

impl Drop for Identity {
    fn drop(&mut self) {
        // SAFETY: it comes from the functions above, and is freed once.
        unsafe { FreeSid(self.0) };
    }
}

windows_link::link!("ntdll.dll" "system" fn NtCreateLowBoxToken(
    token: *mut HANDLE,
    existing: HANDLE,
    access: u32,
    attributes: *const c_void,
    container: PSID,
    capability_count: u32,
    capabilities: *const c_void,
    handle_count: u32,
    handles: *const HANDLE,
) -> i32);
windows_link::link!("ntdll.dll" "system" fn RtlNtStatusToDosError(status: i32) -> u32);

/// The browser's own token, for a process in this container and without privileges.
fn token_for(container: &Identity) -> io::Result<OwnedHandle> {
    // SAFETY: the handles are checked before they are used, and then owned.
    unsafe {
        let mut own = ptr::null_mut();
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY,
            &mut own,
        ))?;
        let own = OwnedHandle::from_raw_handle(own);
        let mut weak = ptr::null_mut();
        check(CreateRestrictedToken(
            own.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            0,
            ptr::null(),
            0,
            ptr::null(),
            0,
            ptr::null(),
            &mut weak,
        ))?;
        let weak = OwnedHandle::from_raw_handle(weak);
        let mut confined = ptr::null_mut();
        let status = NtCreateLowBoxToken(
            &mut confined,
            weak.as_raw_handle(),
            TOKEN_ALL_ACCESS,
            ptr::null(),
            container.0,
            0,
            ptr::null(),
            0,
            ptr::null(),
        );
        if status < 0 {
            let error = RtlNtStatusToDosError(status);
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let confined = OwnedHandle::from_raw_handle(confined);
        let_open_own_objects(&confined, container)?;
        Ok(confined)
    }
}

/// Without this the process could not open the pipes that it makes itself.
fn let_open_own_objects(token: &OwnedHandle, container: &Identity) -> io::Result<()> {
    // SAFETY: the sizes are those of the buffers, which are aligned for what they hold. The list
    // has room for two entries of the largest size.
    unsafe {
        let mut user = [0_usize; 32];
        let mut size = 0;
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut size,
        ))?;
        let user = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut list = [0_u32; 64];
        let list_pointer = list.as_mut_ptr().cast::<ACL>();
        check(InitializeAcl(
            list_pointer,
            size_of_val(&list) as u32,
            ACL_REVISION,
        ))?;
        for who in [user, container.0] {
            check(AddAccessAllowedAce(
                list_pointer,
                ACL_REVISION,
                GENERIC_ALL,
                who,
            ))?;
        }
        let default = TOKEN_DEFAULT_DACL {
            DefaultDacl: list_pointer,
        };
        check(SetTokenInformation(
            token.as_raw_handle(),
            TokenDefaultDacl,
            (&raw const default).cast(),
            size_of_val(&default) as u32,
        ))
    }
}

fn new_job() -> io::Result<OwnedHandle> {
    // SAFETY: the structures have the types and sizes that go with the names.
    unsafe {
        let job = CreateJobObjectW(ptr::null(), ptr::null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
            | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        ))?;
        let windows = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                | JOB_OBJECT_UILIMIT_EXITWINDOWS
                | JOB_OBJECT_UILIMIT_GLOBALATOMS
                | JOB_OBJECT_UILIMIT_HANDLES
                | JOB_OBJECT_UILIMIT_READCLIPBOARD
                | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
        };
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicUIRestrictions,
            (&raw const windows).cast(),
            size_of_val(&windows) as u32,
        ))?;
        Ok(job)
    }
}

/// `PROC_THREAD_ATTRIBUTE_LIST`
pub(crate) struct Attributes {
    /// Of words, because the list has to be aligned.
    memory: Vec<usize>,
}

impl Attributes {
    pub(crate) fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: the first call only asks for the size, and always fails.
        unsafe {
            InitializeProcThreadAttributeList(ptr::null_mut(), count, 0, &mut size);
            let mut memory = vec![0_usize; size.div_ceil(size_of::<usize>())];
            check(InitializeProcThreadAttributeList(
                memory.as_mut_ptr().cast(),
                count,
                0,
                &mut size,
            ))?;
            Ok(Self { memory })
        }
    }

    pub(crate) fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.memory.as_mut_ptr().cast()
    }

    /// # Safety
    ///
    /// `value` must point to `size` bytes of what `attribute` needs, for as long as the list is
    /// used.
    pub(crate) unsafe fn set(
        &mut self,
        attribute: u32,
        value: *mut c_void,
        size: usize,
    ) -> io::Result<()> {
        // SAFETY: the list is initialized, and the caller promises the rest.
        check(unsafe {
            UpdateProcThreadAttribute(
                self.list(),
                0,
                attribute as usize,
                value,
                size,
                ptr::null_mut(),
                ptr::null(),
            )
        })
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the list was initialized in `new`.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

/// The arguments must not need quotes, which those of the browser do not.
pub(crate) fn command_line(program: &Path, arguments: &[&str]) -> OsString {
    let mut line = OsString::from("\"");
    line.push(program);
    line.push("\"");
    for argument in arguments {
        assert!(!argument.is_empty() && !argument.contains(['"', ' ', '\t']));
        line.push(" ");
        line.push(argument);
    }
    line
}

/// Not the browser's environment, as people keep passwords for other programs there.
fn environment_block(variables: &[(OsString, OsString)], windows: &Path) -> Vec<u16> {
    let folder = windows.as_os_str().to_owned();
    let mut variables = variables.to_vec();
    variables.push(("SystemRoot".into(), folder.clone()));
    variables.push(("windir".into(), folder));
    block(variables)
}

/// Variables as Windows takes them for a new process.
pub(crate) fn block(mut variables: Vec<(OsString, OsString)>) -> Vec<u16> {
    // Windows wants them in order.
    variables.sort_by_key(|(name, _)| name.to_ascii_uppercase());
    let mut block = Vec::new();
    for (name, value) in variables {
        block.extend(name.encode_wide());
        block.push(u16::from(b'='));
        block.extend(wide(&value));
    }
    block.push(0);
    block
}

pub(crate) fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

pub(crate) fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
