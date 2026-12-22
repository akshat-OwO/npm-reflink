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
pub(crate) struct Pausing;

impl Drop for Pausing {
    fn drop(&mut self) {
        drop(replace(None));
    }
}

pub(crate) fn at_points(pause: impl FnMut() -> io::Result<()> + 'static) -> Pausing {
    drop(replace(Some(Box::new(pause))));
    Pausing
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
mod tests {
    use std::{cell::Cell, rc::Rc};

    use super::*;

    #[test]
    fn work_pauses_only_on_the_thread_and_in_the_scope_that_asked_for_it() {
        let pauses = Rc::new(Cell::new(0));
        let counted = Rc::clone(&pauses);
        let pausing = at_points(move || {
            counted.set(counted.get() + 1);
            Ok(())
        });
        point().unwrap();
        without(|| point().unwrap());
        std::thread::spawn(|| point().unwrap()).join().unwrap();
        point().unwrap();
        assert_eq!(pauses.get(), 2);
        drop(pausing);
        point().unwrap();
        assert_eq!(pauses.get(), 2);
    }
}
