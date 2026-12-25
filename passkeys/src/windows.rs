//! Asks Windows, which has `webauthn.dll` since version 1903 of Windows 10.

use std::ffi::c_void;
use std::mem::{size_of, transmute, zeroed};
use std::ptr::{addr_of, null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Networking::WindowsWebServices::*;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::core::{BOOL, GUID, HRESULT, PCWSTR};
use windows_sys::{s, w};

use crate::{Answer, AnswerKind, Attestation, Device, Kind, Known, Need, Refusal, Request};

/// The functions, looked up when they are first needed: older systems do not have them, and page
/// processes must not load what they do not use.
struct Library {
    version: u32,
    has_own_device: unsafe extern "system" fn(*mut BOOL) -> HRESULT,
    create: unsafe extern "system" fn(
        HWND,
        *const WEBAUTHN_RP_ENTITY_INFORMATION,
        *const WEBAUTHN_USER_ENTITY_INFORMATION,
        *const WEBAUTHN_COSE_CREDENTIAL_PARAMETERS,
        *const WEBAUTHN_CLIENT_DATA,
        *const WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS,
        *mut *mut WEBAUTHN_CREDENTIAL_ATTESTATION,
    ) -> HRESULT,
    get: unsafe extern "system" fn(
        HWND,
        PCWSTR,
        *const WEBAUTHN_CLIENT_DATA,
        *const WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS,
        *mut *mut WEBAUTHN_ASSERTION,
    ) -> HRESULT,
    free_created: unsafe extern "system" fn(*const WEBAUTHN_CREDENTIAL_ATTESTATION),
    free_used: unsafe extern "system" fn(*const WEBAUTHN_ASSERTION),
    new_id: unsafe extern "system" fn(*mut GUID) -> HRESULT,
    cancel: unsafe extern "system" fn(*const GUID) -> HRESULT,
    error_name: unsafe extern "system" fn(HRESULT) -> PCWSTR,
}

fn library() -> Option<&'static Library> {
    static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| {
            // SAFETY: the types are those of Microsoft's header, and the library stays loaded.
            unsafe {
                let module =
                    LoadLibraryExW(w!("webauthn.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
                if module.is_null() {
                    return None;
                }
                type Function = unsafe extern "system" fn() -> isize;
                let find = |name| GetProcAddress(module, name);
                let version: unsafe extern "system" fn() -> u32 =
                    transmute::<Function, _>(find(s!("WebAuthNGetApiVersionNumber"))?);
                Some(Library {
                    version: version(),
                    has_own_device: transmute::<Function, _>(find(s!(
                        "WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable"
                    ))?),
                    create: transmute::<Function, _>(find(s!(
                        "WebAuthNAuthenticatorMakeCredential"
                    ))?),
                    get: transmute::<Function, _>(find(s!("WebAuthNAuthenticatorGetAssertion"))?),
                    free_created: transmute::<Function, _>(find(s!(
                        "WebAuthNFreeCredentialAttestation"
                    ))?),
                    free_used: transmute::<Function, _>(find(s!("WebAuthNFreeAssertion"))?),
                    new_id: transmute::<Function, _>(find(s!("WebAuthNGetCancellationId"))?),
                    cancel: transmute::<Function, _>(find(s!("WebAuthNCancelCurrentOperation"))?),
                    error_name: transmute::<Function, _>(find(s!("WebAuthNGetErrorName"))?),
                })
            }
        })
        .as_ref()
}

/// Whether this Windows knows passkeys.
pub fn is_available() -> bool {
    library().is_some_and(|library| library.version >= 1)
}

/// Whether Windows Hello is set up. Shows nothing.
pub fn has_own_device() -> bool {
    let mut has_one = 0;
    // SAFETY: writes one number.
    library().is_some_and(|library| unsafe { (library.has_own_device)(&mut has_one) } >= 0)
        && has_one != 0
}

/// A question to the person. `ask` waits for the answer, so it needs a thread of its own.
pub struct Asking {
    library: &'static Library,
    id: GUID,
    is_cancelled: AtomicBool,
}

impl Asking {
    pub fn new() -> Option<Self> {
        let library = library()?;
        // SAFETY: fills in the number.
        let id = unsafe {
            let mut id = zeroed();
            ((library.new_id)(&mut id) >= 0).then_some(id)?
        };
        Some(Self {
            library,
            id,
            is_cancelled: AtomicBool::new(false),
        })
    }

    /// Takes the question away again.
    pub fn cancel(&self) {
        self.is_cancelled.store(true, Ordering::SeqCst);
        // SAFETY: the number is valid.
        unsafe { (self.library.cancel)(&self.id) };
    }

    /// The window of Windows shows on top of `window`. The caller has checked that the page at
    /// `origin` belongs to the site.
    pub fn ask(
        &self,
        window: isize,
        request: &Request,
        origin: &str,
        is_private: bool,
    ) -> Result<Answer, Refusal> {
        if self.is_cancelled.load(Ordering::SeqCst) {
            return Err(Refusal::NotAllowed);
        }
        let window = window as HWND;
        let mut client_data = request.client_data(origin);
        let signed = WEBAUTHN_CLIENT_DATA {
            dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cbClientDataJSON: client_data.len() as u32,
            pbClientDataJSON: client_data.as_mut_ptr(),
            pwszHashAlgId: w!("SHA-256"),
        };
        let (id, authenticator_data, transport, kind) = match &request.kind {
            Kind::Create(_) => self.create(window, request, &signed, is_private)?,
            Kind::Use { .. } => self.get(window, request, &signed, is_private)?,
        };
        Ok(Answer {
            id,
            client_data,
            authenticator_data,
            is_own_device: transport
                .map(|transport| transport & WEBAUTHN_CTAP_TRANSPORT_INTERNAL != 0),
            kind,
        })
    }

    fn create(
        &self,
        window: HWND,
        request: &Request,
        signed: &WEBAUTHN_CLIENT_DATA,
        is_private: bool,
    ) -> Result<Parts, Refusal> {
        let Kind::Create(create) = &request.kind else {
            return Err(Refusal::Unknown);
        };
        let (site, site_name) = (wide(&request.site), wide(&create.site_name));
        let (user_name, display_name) = (wide(&create.user_name), wide(&create.display_name));
        let site = WEBAUTHN_RP_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_RP_ENTITY_INFORMATION_CURRENT_VERSION,
            pwszId: site.as_ptr(),
            pwszName: site_name.as_ptr(),
            pwszIcon: null(),
        };
        let user = WEBAUTHN_USER_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_USER_ENTITY_INFORMATION_CURRENT_VERSION,
            cbId: create.user_id.len() as u32,
            pbId: create.user_id.as_ptr().cast_mut(),
            pwszName: user_name.as_ptr(),
            pwszIcon: null(),
            pwszDisplayName: display_name.as_ptr(),
        };
        let mut algorithms: Vec<_> = create
            .algorithms
            .iter()
            .map(|algorithm| WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
                dwVersion: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
                pwszCredentialType: PUBLIC_KEY,
                lAlg: *algorithm,
            })
            .collect();
        let algorithms = WEBAUTHN_COSE_CREDENTIAL_PARAMETERS {
            cCredentialParameters: algorithms.len() as u32,
            pCredentialParameters: algorithms.as_mut_ptr(),
        };
        let mut excluded = List::new(&create.excluded);
        let mut id = self.id;

        // SAFETY: nulls are fine for all of these.
        let mut options: WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS = unsafe { zeroed() };
        options.dwVersion = match self.library.version {
            ..3 => 3,
            3 => 4,
            4.. => 5,
        };
        options.dwTimeoutMilliseconds = request.timeout;
        options.dwAuthenticatorAttachment = match create.device {
            Device::Any => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY,
            Device::Own => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_PLATFORM,
            Device::Other => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM,
        };
        options.bRequireResidentKey = (create.discoverable == Need::Required).into();
        options.dwUserVerificationRequirement = verification(request.verification);
        options.dwAttestationConveyancePreference = match create.attestation {
            Attestation::None => WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_NONE,
            Attestation::Indirect => WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_INDIRECT,
            Attestation::Direct => WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_DIRECT,
        };
        options.pCancellationId = &mut id;
        options.pExcludeCredentialList = excluded.pointer();
        // Since version 4.
        options.bPreferResidentKey = (create.discoverable == Need::Preferred).into();
        // Since version 5.
        options.bBrowserInPrivateMode = is_private.into();

        let mut made = null_mut();
        // SAFETY: all that the pointers lead to lives until after the call.
        let result = unsafe {
            (self.library.create)(
                window,
                &site,
                &user,
                &algorithms,
                signed,
                &options,
                &mut made,
            )
        };
        self.check(result)?;
        if made.is_null() {
            return Err(Refusal::Unknown);
        }
        // SAFETY: Windows has filled in the fields of the version that it names. Later fields may
        // not be there, so there must be no reference to the whole.
        unsafe {
            let version = (*made).dwVersion;
            let transport = (version >= WEBAUTHN_CREDENTIAL_ATTESTATION_VERSION_3)
                .then(|| addr_of!((*made).dwUsedTransport).read());
            let parts = (
                copy((*made).pbCredentialId, (*made).cbCredentialId),
                copy((*made).pbAuthenticatorData, (*made).cbAuthenticatorData),
                transport,
                AnswerKind::Created {
                    attestation: copy((*made).pbAttestationObject, (*made).cbAttestationObject),
                    transports: names(transport.unwrap_or(0)),
                    is_discoverable: (version >= WEBAUTHN_CREDENTIAL_ATTESTATION_VERSION_4)
                        .then(|| addr_of!((*made).bResidentKey).read() != 0),
                },
            );
            (self.library.free_created)(made);
            Ok(parts)
        }
    }

    fn get(
        &self,
        window: HWND,
        request: &Request,
        signed: &WEBAUTHN_CLIENT_DATA,
        is_private: bool,
    ) -> Result<Parts, Refusal> {
        let Kind::Use { allowed, app_id } = &request.kind else {
            return Err(Refusal::Unknown);
        };
        let site = wide(&request.site);
        let app_id = app_id.as_deref().map(wide);
        let mut is_for_app_id = 0;
        let mut allowed = List::new(allowed);
        let mut id = self.id;

        // SAFETY: nulls are fine for all of these.
        let mut options: WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS = unsafe { zeroed() };
        options.dwVersion = match self.library.version {
            ..3 => 4,
            3 => 5,
            4.. => 6,
        };
        options.dwTimeoutMilliseconds = request.timeout;
        options.dwAuthenticatorAttachment = WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY;
        options.dwUserVerificationRequirement = verification(request.verification);
        if let Some(app_id) = &app_id {
            options.pwszU2fAppId = app_id.as_ptr();
            options.pbU2fAppId = &mut is_for_app_id;
        }
        options.pCancellationId = &mut id;
        options.pAllowCredentialList = allowed.pointer();
        // Since version 6.
        options.bBrowserInPrivateMode = is_private.into();

        let mut used = null_mut();
        // SAFETY: all that the pointers lead to lives until after the call.
        let result =
            unsafe { (self.library.get)(window, site.as_ptr(), signed, &options, &mut used) };
        self.check(result)?;
        if used.is_null() {
            return Err(Refusal::Unknown);
        }
        // SAFETY: as in `create`.
        unsafe {
            let transport = ((*used).dwVersion >= WEBAUTHN_ASSERTION_VERSION_4)
                .then(|| addr_of!((*used).dwUsedTransport).read());
            let user_id = copy((*used).pbUserId, (*used).cbUserId);
            let parts = (
                copy((*used).Credential.pbId, (*used).Credential.cbId),
                copy((*used).pbAuthenticatorData, (*used).cbAuthenticatorData),
                transport,
                AnswerKind::Used {
                    signature: copy((*used).pbSignature, (*used).cbSignature),
                    user_id: (!user_id.is_empty()).then_some(user_id),
                    is_for_app_id: is_for_app_id != 0,
                },
            );
            (self.library.free_used)(used);
            Ok(parts)
        }
    }

    fn check(&self, result: HRESULT) -> Result<(), Refusal> {
        if result >= 0 {
            return Ok(());
        }
        // SAFETY: gives a text that ends with a zero and stays there.
        let name = unsafe {
            let start = (self.library.error_name)(result);
            let length = (0..64).take_while(|index| *start.add(*index) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(start, length))
        };
        Err(match name.as_str() {
            "InvalidStateError" => Refusal::InvalidState,
            "ConstraintError" => Refusal::Constraint,
            "NotSupportedError" => Refusal::NotSupported,
            "NotAllowedError" => Refusal::NotAllowed,
            _ => Refusal::Unknown,
        })
    }
}

/// The passkey, what its device says, how that was reached, and the rest.
type Parts = (Vec<u8>, Vec<u8>, Option<u32>, AnswerKind);

const PUBLIC_KEY: PCWSTR = w!("public-key");

const TRANSPORTS: [(u32, &str); 5] = [
    (WEBAUTHN_CTAP_TRANSPORT_USB, "usb"),
    (WEBAUTHN_CTAP_TRANSPORT_NFC, "nfc"),
    (WEBAUTHN_CTAP_TRANSPORT_BLE, "ble"),
    (WEBAUTHN_CTAP_TRANSPORT_INTERNAL, "internal"),
    (WEBAUTHN_CTAP_TRANSPORT_HYBRID, "hybrid"),
];

fn names(transports: u32) -> Vec<String> {
    let names = TRANSPORTS.iter().filter(|(bit, _)| transports & bit != 0);
    names.map(|(_, name)| (*name).to_owned()).collect()
}

/// Passkeys as Windows wants them.
struct List {
    /// The entries point here.
    _ids: Vec<Vec<u8>>,
    _entries: Vec<WEBAUTHN_CREDENTIAL_EX>,
    _pointers: Vec<*mut WEBAUTHN_CREDENTIAL_EX>,
    list: WEBAUTHN_CREDENTIAL_LIST,
}

impl List {
    fn new(known: &[Known]) -> Self {
        let mut ids: Vec<_> = known.iter().map(|known| known.id.clone()).collect();
        let mut entries: Vec<_> = known
            .iter()
            .zip(&mut ids)
            .map(|(known, id)| WEBAUTHN_CREDENTIAL_EX {
                dwVersion: WEBAUTHN_CREDENTIAL_EX_CURRENT_VERSION,
                cbId: id.len() as u32,
                pbId: id.as_mut_ptr(),
                pwszCredentialType: PUBLIC_KEY,
                dwTransports: TRANSPORTS
                    .iter()
                    .filter(|(_, name)| known.transports.iter().any(|other| other == name))
                    .fold(0, |all, (bit, _)| all | bit),
            })
            .collect();
        let mut pointers: Vec<_> = entries.iter_mut().map(|entry| &raw mut *entry).collect();
        let list = WEBAUTHN_CREDENTIAL_LIST {
            cCredentials: pointers.len() as u32,
            ppCredentials: pointers.as_mut_ptr(),
        };
        Self {
            _ids: ids,
            _entries: entries,
            _pointers: pointers,
            list,
        }
    }

    fn pointer(&mut self) -> *mut WEBAUTHN_CREDENTIAL_LIST {
        if self.list.cCredentials == 0 {
            null_mut()
        } else {
            &mut self.list
        }
    }
}

fn verification(need: Need) -> u32 {
    match need {
        Need::Required => WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
        Need::Preferred => WEBAUTHN_USER_VERIFICATION_REQUIREMENT_PREFERRED,
        Need::Discouraged => WEBAUTHN_USER_VERIFICATION_REQUIREMENT_DISCOURAGED,
    }
}

/// With a zero at the end, and none before it.
fn wide(text: &str) -> Vec<u16> {
    let letters = text.encode_utf16().filter(|letter| *letter != 0);
    letters.chain([0]).collect()
}

/// # Safety
/// There have to be that many bytes, unless it is null.
unsafe fn copy(start: *const u8, length: u32) -> Vec<u8> {
    if start.is_null() {
        return Vec::new();
    }
    // SAFETY: see above.
    unsafe { std::slice::from_raw_parts(start, length as usize) }.to_vec()
}

// A window's handle is as large as a pointer.
const _: () = assert!(size_of::<isize>() == size_of::<*mut c_void>());
