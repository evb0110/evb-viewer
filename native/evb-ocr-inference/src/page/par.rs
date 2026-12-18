//! EVB supplies one synchronous execution lane per recognizer. No worker pool.
pub fn threads() -> usize {
    1
}
pub fn with_threads<R>(_n: usize, f: impl FnOnce() -> R) -> R {
    f()
}
pub fn run(n: usize, f: impl Fn(usize)) {
    for i in 0..n {
        f(i);
    }
}
pub fn join<A, B>(a: impl FnOnce() -> A, b: impl FnOnce() -> B) -> (A, B) {
    (a(), b())
}
pub fn map<T, R>(items: &[T], _min: usize, f: impl Fn(&T) -> R) -> Vec<R> {
    items.iter().map(f).collect()
}
pub fn rows_mut<T>(out: &mut [T], _row: usize, _min: usize, f: impl Fn(usize, &mut [T])) {
    f(0, out)
}
