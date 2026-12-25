use std::cell::Cell;

#[derive(Default)]
pub struct Stop(Cell<bool>);
impl Stop {
    pub fn stop(&self) {
        self.0.set(true);
    }
    pub fn stopped(&self) -> bool {
        self.0.get()
    }
}
