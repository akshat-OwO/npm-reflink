use std::{cell::RefCell, io};

type Pause = Box<dyn FnMut() -> io::Result<()>>;

thread_local! {
    static PAUSE: RefCell<Option<Pause>> = const { RefCell::new(None) };
}

fn replace(pause: Option<Pause>) -> Option<Pause> {
    PAUSE
        .try_with(|current| {
            current
                .try_borrow_mut()
                .ok()
                .and_then(|mut current| std::mem::replace(&mut *current, pause))
        })
        .ok()
        .flatten()
}

#[must_use = "the work stops pausing as soon as this is dropped"]
pub(crate) struct Pausing(Option<Pause>);

impl Drop for Pausing {
    fn drop(&mut self) {
        drop(replace(self.0.take()));
    }
}

pub(crate) fn at_points(pause: impl FnMut() -> io::Result<()> + 'static) -> Pausing {
    Pausing(replace(Some(Box::new(pause))))
}

pub(crate) fn point() -> io::Result<()> {
    PAUSE
        .try_with(|current| match current.try_borrow_mut() {
            Ok(mut current) => current.as_mut().map_or(Ok(()), |pause| pause()),
            Err(_) => Ok(()),
        })
        .unwrap_or(Ok(()))
}

pub(crate) fn without<T>(work: impl FnOnce() -> T) -> T {
    let pause = replace(None);
    let done = work();
    drop(replace(pause));
    done
}

#[cfg(test)]
mod tests;
