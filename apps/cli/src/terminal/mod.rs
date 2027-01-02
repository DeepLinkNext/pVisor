#[cfg(unix)]
pub(crate) mod diff;
#[cfg(unix)]
pub(crate) mod shell;
#[cfg(unix)]
pub(crate) mod unix;
#[cfg(any(windows, test))]
pub(crate) mod windows;

#[cfg(unix)]
pub(crate) fn bytes(value: u64) -> String {
    let mut size = value as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if size < 1024.0 || unit == "TiB" {
            return if unit == "B" {
                format!("{value} B")
            } else {
                format!("{size:.1} {unit}")
            };
        }
        size /= 1024.0;
    }
    unreachable!()
}
