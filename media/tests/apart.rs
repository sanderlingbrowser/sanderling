//! Plays the same files with the decoders in a process of their own, which is locked in, as in the
//! browser.

#[path = "play.rs"]
mod play;

/// Whatever has decoded films here before, no library with a decoder from Microsoft's store may be
/// in this process, which stands for the browser.
#[cfg(windows)]
#[test]
fn store_decoders_stay_apart() {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows::Win32::System::ProcessStatus::K32EnumProcessModules;
    use windows::Win32::System::Threading::GetCurrentProcess;

    play::newer_kinds_of_video();
    let mut modules = [HMODULE::default(); 1024];
    let mut size = 0;
    // SAFETY: the size is that of the list, and all modules stay loaded.
    let paths: Vec<_> = unsafe {
        let all = size_of_val(&modules) as u32;
        assert!(
            K32EnumProcessModules(GetCurrentProcess(), modules.as_mut_ptr(), all, &mut size)
                .as_bool()
        );
        let modules = modules.iter().take(size as usize / size_of::<HMODULE>());
        modules
            .map(|module| {
                let mut path = [0; 1024];
                let length = GetModuleFileNameW(Some(*module), &mut path) as usize;
                String::from_utf16_lossy(&path[..length])
            })
            .collect()
    };
    let decoders: Vec<_> = paths.iter().filter(|path| path.contains("WindowsApps")).collect();
    assert!(decoders.is_empty(), "{decoders:?}");
    println!("The browser has loaded none of them");
}
