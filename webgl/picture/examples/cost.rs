//! What it costs to have OpenGL and Vulkan in one process.
fn main() {
    #[cfg(target_os = "linux")]
    {
        let say = |what: &str| {
            let text = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap();
            let line = text.lines().find(|line| line.starts_with("Pss:")).unwrap().to_owned();
            println!("{what}: {line}");
        };
        say("nothing");
        let context = sanderling_picture::surfaceless::Context::new().unwrap();
        say("OpenGL");
        let mut canvas = sanderling_picture::surfaceless::canvas(&context, sanderling_picture::surfaceless::exporters()).unwrap();
        say("Vulkan");
        for _ in 0..3 {
            canvas.begin([1280, 900]).unwrap();
            let _ = canvas.end();
        }
        say("pictures");
    }
}
