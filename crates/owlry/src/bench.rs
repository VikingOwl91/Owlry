//! Dev-only exit points for instruction-count benchmarks (feature `bench-exit`).
//!
//! `perf stat -e instructions:u` counts a whole process, so a client run is
//! cut off at a fixed point: `OWLRY_BENCH_EXIT` names the first painted frame
//! after which the process exits.
//!
//! - `first-frame`: the first frame painted after the window is mapped.
//! - `results`: the first frame painted after the initial (empty-query)
//!   results were placed in the list.
//! - `query=<text>`: the first frame painted after the results for the entry
//!   text `<text>` were placed in the list (the typing path).
//!
//! `OWLRY_BENCH_FULL_REPAINT` (any value) makes a client that repaints in
//! parts repaint the whole frame every time, so `scripts/bench-client
//! --pixel-check` can compare the two.
//!
//! Never part of `full`. Without the feature the hooks below are empty, so
//! callers need no `#[cfg]` and a release build keeps none of this.

pub use hooks::*;

#[cfg(feature = "bench-exit")]
mod hooks {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Debug, PartialEq, Eq)]
    enum ExitPoint {
        FirstFrame,
        Results(String),
    }

    fn parse(value: &str) -> Option<ExitPoint> {
        match value {
            "first-frame" => Some(ExitPoint::FirstFrame),
            "results" => Some(ExitPoint::Results(String::new())),
            _ => value
                .strip_prefix("query=")
                .map(|q| ExitPoint::Results(q.to_owned())),
        }
    }

    fn exit_point() -> Option<&'static ExitPoint> {
        static POINT: OnceLock<Option<ExitPoint>> = OnceLock::new();
        POINT
            .get_or_init(|| parse(&std::env::var("OWLRY_BENCH_EXIT").ok()?))
            .as_ref()
    }

    /// Whether every frame is to be repainted whole.
    pub fn full_repaint() -> bool {
        static FULL: OnceLock<bool> = OnceLock::new();
        *FULL.get_or_init(|| std::env::var_os("OWLRY_BENCH_FULL_REPAINT").is_some())
    }

    static RESULTS_SHOWN: AtomicBool = AtomicBool::new(false);

    /// The list now holds the results for the entry text `query`.
    pub fn results_shown(query: &str) {
        if matches!(exit_point(), Some(ExitPoint::Results(q)) if q == query) {
            RESULTS_SHOWN.store(true, Ordering::Relaxed);
        }
    }

    /// True once a frame has been painted that the configured exit point waits for.
    pub fn should_exit_after_paint() -> bool {
        match exit_point() {
            Some(ExitPoint::FirstFrame) => true,
            Some(ExitPoint::Results(_)) => RESULTS_SHOWN.load(Ordering::Relaxed),
            None => false,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_every_exit_point() {
            assert_eq!(parse("first-frame"), Some(ExitPoint::FirstFrame));
            assert_eq!(parse("results"), Some(ExitPoint::Results(String::new())));
            assert_eq!(
                parse("query=fir"),
                Some(ExitPoint::Results("fir".to_owned()))
            );
            assert_eq!(parse("bogus"), None);
        }
    }
}

#[cfg(not(feature = "bench-exit"))]
mod hooks {
    /// Never: there is no bench to compare against.
    pub fn full_repaint() -> bool {
        false
    }

    /// Nothing waits for it.
    pub fn results_shown(_query: &str) {}

    /// Never: nothing exits early.
    pub fn should_exit_after_paint() -> bool {
        false
    }
}
