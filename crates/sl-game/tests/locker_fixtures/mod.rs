use std::path::Path;

pub fn available<'a>(paths: impl IntoIterator<Item = &'a Path>) -> bool {
    let mut available = true;
    for path in paths {
        if !path.is_file() {
            assert!(
                std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref() != Ok("1"),
                "required locker fixture missing: {}",
                path.display()
            );
            eprintln!("skipped: locker fixture missing: {}", path.display());
            available = false;
        }
    }
    available
}
