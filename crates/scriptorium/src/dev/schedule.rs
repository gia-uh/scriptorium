use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const COMPILE_QUIET: Duration = Duration::from_millis(150);
const BOOK_QUIET: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Book {
    pub revision: u64,
    pub edition: String,
}

struct Job<T> {
    book: Book,
    waiters: Vec<T>,
}

pub(super) struct Schedule<T> {
    revision: u64,
    observed: Option<Instant>,
    compiling: Option<u64>,
    compiled: Option<(u64, bool)>,
    active: Option<Job<T>>,
    explicit: VecDeque<Job<T>>,
}

impl<T> Schedule<T> {
    pub fn new() -> Self {
        Self {
            revision: 1,
            observed: None,
            compiling: None,
            compiled: None,
            active: None,
            explicit: VecDeque::new(),
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn rendering(&self) -> Option<&Book> {
        self.active.as_ref().map(|job| &job.book)
    }

    pub fn queued(&self) -> usize {
        self.explicit.len()
    }

    /// The caller sends a conflict to every returned waiter. An obsolete
    /// active render keeps its slot until the renderer actually exits.
    pub fn observe(&mut self, now: Instant) -> Vec<T> {
        self.revision += 1;
        self.observed = Some(now);
        self.compiled = None;
        let mut cancelled: Vec<_> = self
            .explicit
            .drain(..)
            .flat_map(|job| job.waiters)
            .collect();
        if let Some(active) = &mut self.active {
            cancelled.append(&mut active.waiters);
        }
        cancelled
    }

    pub fn start_compile(&mut self, now: Instant) -> Option<u64> {
        if self.compiling.is_some()
            || self.compiled.is_some()
            || self
                .observed
                .is_some_and(|observed| now.duration_since(observed) < COMPILE_QUIET)
        {
            return None;
        }
        self.compiling = Some(self.revision);
        Some(self.revision)
    }

    pub fn discard_compile(&mut self, revision: u64) {
        assert_eq!(self.compiling.take(), Some(revision));
    }

    /// Accept a completion only after the coordinator checks the snapshot.
    /// A stable compilation error is also terminal for this revision.
    pub fn finish_compile(&mut self, revision: u64, exportable: bool) -> bool {
        assert_eq!(self.compiling.take(), Some(revision));
        if revision != self.revision {
            return false;
        }
        self.compiled = Some((revision, exportable));
        true
    }

    /// Call after validating the requested edition and checking the cache.
    /// Return the waiter when the revision cannot accept a new request.
    pub fn enqueue(&mut self, book: Book, waiter: T) -> Result<(), T> {
        if self.compiled != Some((book.revision, true)) {
            return Err(waiter);
        }
        let existing = self
            .active
            .iter_mut()
            .chain(self.explicit.iter_mut())
            .find(|job| job.book == book);
        if let Some(job) = existing {
            job.waiters.push(waiter);
        } else {
            self.explicit.push_back(Job {
                book,
                waiters: vec![waiter],
            });
        }
        Ok(())
    }

    /// Supply the current idle selection only if it still needs pagination.
    pub fn start_book(
        &mut self,
        now: Instant,
        started: Instant,
        idle: Option<Book>,
    ) -> Option<Book> {
        if self.active.is_some() {
            return None;
        }
        let next = self.explicit.pop_front().or_else(|| {
            let book = idle?;
            (self.compiled == Some((book.revision, true))
                && now.duration_since(self.observed.unwrap_or(started)) >= BOOK_QUIET)
                .then(|| Job {
                    book,
                    waiters: Vec::new(),
                })
        })?;
        let book = next.book.clone();
        self.active = Some(next);
        Some(book)
    }

    /// The coordinator still needs to check inputs before publishing bytes
    /// or replying to these waiters.
    pub fn finish_book(&mut self, book: &Book) -> Option<Vec<T>> {
        let active = self.active.take().expect("full render must have started");
        assert_eq!(&active.book, book);
        (self.revision == book.revision).then_some(active.waiters)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(revision: u64, edition: &str) -> Book {
        Book {
            revision,
            edition: edition.into(),
        }
    }

    #[test]
    fn slow_first_build_is_discarded_and_saves_coalesce() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut schedule = Schedule::new();
        assert_eq!(schedule.start_compile(at(0)), Some(1));
        assert!(schedule.observe(at(40)).is_empty());
        assert_eq!(schedule.revision(), 2);
        assert!(schedule.observe(at(90)).is_empty());
        assert_eq!(schedule.revision(), 3);
        assert!(!schedule.finish_compile(1, true));
        assert_eq!(schedule.start_compile(at(239)), None);
        assert_eq!(schedule.enqueue(book(3, "pdf"), 1), Err(1));
        assert_eq!(schedule.start_compile(at(240)), Some(3));
        assert!(schedule.finish_compile(3, true));
        assert_eq!(schedule.enqueue(book(1, "pdf"), 2), Err(2));
        assert_eq!(schedule.enqueue(book(3, "pdf"), 3), Ok(()));
        assert_eq!(
            schedule.start_book(at(240), start, None),
            Some(book(3, "pdf"))
        );
        assert_eq!(schedule.finish_book(&book(3, "pdf")), Some(vec![3]));
    }

    #[test]
    fn stable_empty_or_failed_compilation_waits_for_a_new_observation() {
        let start = Instant::now();
        let mut schedule = Schedule::new();
        assert_eq!(schedule.start_compile(start), Some(1));
        assert!(schedule.finish_compile(1, false));
        let quiet = start + BOOK_QUIET;
        assert_eq!(schedule.start_compile(quiet), None);
        assert_eq!(schedule.enqueue(book(1, "pdf"), 1), Err(1));
        assert_eq!(
            schedule.start_book(quiet, start, Some(book(1, "pdf"))),
            None
        );
    }

    #[test]
    fn coverage_loss_allows_a_retry_without_counting_a_duplicate_fault() {
        let start = Instant::now();
        let mut schedule = Schedule::<usize>::new();
        assert_eq!(schedule.start_compile(start), Some(1));
        assert!(schedule.observe(start).is_empty());
        schedule.discard_compile(1);
        let quiet = start + COMPILE_QUIET;
        assert_eq!(schedule.start_compile(quiet), Some(2));
        schedule.discard_compile(2);
        // A recovery attempt failed with the same unresolved coverage fault.
        assert_eq!(
            schedule.start_compile(quiet + Duration::from_secs(1)),
            Some(2)
        );
        assert!(schedule.finish_compile(2, true));
    }

    #[test]
    fn exact_requests_join_and_explicit_editions_run_fifo() {
        let start = Instant::now();
        let mut schedule = Schedule::new();
        assert_eq!(schedule.start_compile(start), Some(1));
        assert!(schedule.finish_compile(1, true));
        let press = book(1, "press");
        let draft = book(1, "draft");
        let idle = book(1, "idle");
        let quiet = start + Duration::from_secs(2);
        assert_eq!(schedule.start_book(start, start, Some(press.clone())), None);
        assert_eq!(
            schedule.start_book(quiet, start, Some(press.clone())),
            Some(press.clone())
        );
        assert_eq!(schedule.enqueue(press.clone(), 1), Ok(()));
        assert_eq!(schedule.enqueue(draft.clone(), 2), Ok(()));
        assert_eq!(schedule.enqueue(press.clone(), 3), Ok(()));
        assert_eq!(schedule.start_book(quiet, start, Some(idle.clone())), None);
        // The outcome of the first render does not block the next job.
        assert_eq!(schedule.finish_book(&press), Some(vec![1, 3]));
        assert_eq!(
            schedule.start_book(quiet, start, Some(idle.clone())),
            Some(draft.clone())
        );
        assert_eq!(schedule.finish_book(&draft), Some(vec![2]));
        assert_eq!(
            schedule.start_book(quiet, start, Some(idle.clone())),
            Some(idle)
        );
    }

    #[test]
    fn observation_cancels_pending_and_active_waiters_but_keeps_render_slot() {
        let start = Instant::now();
        let mut schedule = Schedule::new();
        let old = book(1, "press");
        assert_eq!(schedule.start_compile(start), Some(1));
        assert!(schedule.finish_compile(1, true));
        assert_eq!(schedule.enqueue(old.clone(), 1), Ok(()));
        assert_eq!(schedule.start_book(start, start, None), Some(old.clone()));
        assert_eq!(schedule.enqueue(book(1, "draft"), 2), Ok(()));
        assert_eq!(schedule.enqueue(old.clone(), 3), Ok(()));
        assert_eq!(schedule.observe(start), vec![2, 1, 3]);
        assert!(schedule.observe(start).is_empty());
        let next = start + COMPILE_QUIET;
        assert_eq!(schedule.start_compile(next), Some(3));
        assert!(schedule.finish_compile(3, true));
        let current = book(3, "press");
        assert_eq!(schedule.enqueue(current.clone(), 4), Ok(()));
        assert_eq!(schedule.start_book(next, start, None), None);
        assert_eq!(schedule.finish_book(&old), None);
        assert_eq!(
            schedule.start_book(next, start, None),
            Some(current.clone())
        );
        assert_eq!(schedule.finish_book(&current), Some(vec![4]));
    }
}
