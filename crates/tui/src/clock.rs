//! Time source for components that start timers. The original uses `setTimeout`/`setInterval`;
//! here a component reads the current time in milliseconds from a [`Clock`] when it arms a timer and
//! exposes `poll(now)` and `next_deadline()` so the caller can expire it.

use std::rc::Rc;

pub type Clock = Rc<dyn Fn() -> f64>;

pub fn zero_clock() -> Clock {
    Rc::new(|| 0.0)
}
