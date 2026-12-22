#[cfg(debug_assertions)]
mod injected;

#[cfg(not(debug_assertions))]
use std::io;

#[cfg(debug_assertions)]
pub use self::injected::{armed, point, step};

#[cfg(not(debug_assertions))]
#[inline(always)]
pub fn armed(_name: &str) -> bool {
    false
}

#[cfg(not(debug_assertions))]
#[inline(always)]
pub fn point(_name: &str) {}

#[cfg(not(debug_assertions))]
#[inline(always)]
pub fn step<T>(_name: &str, run: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    run()
}
