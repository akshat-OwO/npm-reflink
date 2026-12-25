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
    {
        let inner_pauses = Rc::new(Cell::new(0));
        let inner_counted = Rc::clone(&inner_pauses);
        let _inner = at_points(move || {
            inner_counted.set(inner_counted.get() + 1);
            Ok(())
        });
        point().unwrap();
        assert_eq!(inner_pauses.get(), 1);
    }
    point().unwrap();
    assert_eq!(pauses.get(), 2);
    drop(pausing);
    point().unwrap();
    assert_eq!(pauses.get(), 2);
}
