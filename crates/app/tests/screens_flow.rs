//! Screen stacks driven through a real headless run: every transition,
//! the default hooks, and the digest.

use std::cell::RefCell;
use std::rc::Rc;

use renew_app::screens::{Screen, Screens, Transition};
use renew_app::{App, AppError, Context, Event, Game, RunMode};

type Log = Rc<RefCell<Vec<String>>>;
type Script = Vec<(u64, fn(&Log) -> Transition)>;

struct Bare;
impl Game for Bare {}

/// A screen that records every hook and answers each tick from a script.
struct Probe {
    name: &'static str,
    log: Log,
    on_tick: Script,
    transparent: bool,
}

impl Probe {
    fn new(name: &'static str, log: &Log) -> Self {
        Self {
            name,
            log: log.clone(),
            on_tick: Vec::new(),
            transparent: false,
        }
    }
    fn note(&self, what: &str) {
        self.log.borrow_mut().push(format!("{}:{what}", self.name));
    }
}

impl Screen for Probe {
    fn enter(&mut self, _: &mut Context) -> Result<(), AppError> {
        self.note("enter");
        Ok(())
    }
    fn exit(&mut self, _: &mut Context) {
        self.note("exit");
    }
    fn pause(&mut self, _: &mut Context) {
        self.note("pause");
    }
    fn resume(&mut self, _: &mut Context) {
        self.note("resume");
    }
    fn event(&mut self, _: &mut Context, event: &Event) -> Transition {
        if matches!(event, Event::Quit) {
            self.note("quit-event");
        }
        Transition::None
    }
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<Transition, AppError> {
        let tick = ctx.time.tick();
        let found = self.on_tick.iter().find(|(at, _)| *at == tick);
        Ok(found.map_or(Transition::None, |(_, make)| make(&self.log)))
    }
    fn update(&mut self, _: &mut Context, _: f32) -> Result<Transition, AppError> {
        self.note("update");
        Ok(Transition::None)
    }
    fn render(&mut self, _: &mut Context, _: f32) -> Result<(), AppError> {
        Ok(())
    }
    fn updates_below(&self) -> bool {
        self.transparent
    }
    fn draws_below(&self) -> bool {
        self.transparent
    }
    fn digest(&self, _: &Context) -> u64 {
        7
    }
}

fn run(screens: Screens, ticks: u64) -> Result<renew_app::RunReport, AppError> {
    App::new("screens")
        .mode(RunMode::Headless)
        .ticks(Some(ticks))
        .run(screens)
}

#[test]
fn push_pause_pop_resume_and_shutdown_exit_in_order() {
    let log: Log = Rc::default();
    let mut base = Probe::new("base", &log);
    base.on_tick = vec![(0, |log| {
        let mut over = Probe::new("over", log);
        over.transparent = true;
        over.on_tick = vec![(2, |_| Transition::Pop)];
        Transition::push(over)
    })];
    let screens = Screens::new(base);
    assert_eq!(screens.depth(), 1);
    assert!(format!("{screens:?}").contains("depth"));
    let report = run(screens, 4).unwrap();
    let log = log.borrow();
    let order: Vec<&str> = log
        .iter()
        .map(String::as_str)
        .filter(|entry| !entry.ends_with("update"))
        .collect();
    assert_eq!(
        order,
        [
            "base:enter",
            "base:pause",
            "over:enter",
            "over:exit",
            "base:resume",
            "base:quit-event",
            "base:exit"
        ]
    );
    // Depth 1 and one screen digest of 7, folded.
    let again = run(Screens::new(Probe::new("x", &Rc::default())), 1).unwrap();
    assert_eq!(report.digest, again.digest);
    assert_ne!(report.digest, 0);
}

#[test]
fn replace_reset_and_quit_rebuild_the_stack() {
    let log: Log = Rc::default();
    let mut first = Probe::new("first", &log);
    first.on_tick = vec![(0, |log| Transition::replace(Probe::new("second", log)))];
    let report = run(Screens::new(first), 3).unwrap();
    assert_eq!(report.ticks, 3);
    let log = log.borrow();
    assert!(log.contains(&"first:exit".to_string()));
    assert!(log.contains(&"second:enter".to_string()));
    assert!(
        !log.contains(&"first:pause".to_string()),
        "replace does not pause"
    );

    let log: Log = Rc::default();
    let mut quitter = Probe::new("q", &log);
    quitter.on_tick = vec![(1, |_| Transition::Quit)];
    let report = run(Screens::new(quitter), 50).unwrap();
    assert_eq!(report.ticks, 2);

    let mut resetter = Probe::new("r", &log);
    resetter.on_tick = vec![(0, |log| Transition::reset(Probe::new("r2", log)))];
    run(Screens::new(resetter), 1).unwrap();
    assert!(log.borrow().contains(&"r:exit".to_string()));
    assert!(log.borrow().contains(&"r2:enter".to_string()));

    let mut popper = Probe::new("p", &log);
    popper.on_tick = vec![(0, |_| Transition::Pop)];
    let report = run(Screens::new(popper), 50).unwrap();
    assert_eq!(report.ticks, 1, "popping the last screen ends the run");
}

#[test]
fn a_screen_that_refuses_to_enter_fails_the_run() {
    struct Refuses;
    impl Screen for Refuses {
        fn enter(&mut self, _: &mut Context) -> Result<(), AppError> {
            Err(AppError::msg("no level"))
        }
    }
    let error = run(Screens::new(Refuses), 1).unwrap_err();
    assert!(error.to_string().contains("no level"), "{error}");

    let log: Log = Rc::default();
    let mut base = Probe::new("b", &log);
    base.on_tick = vec![(0, |_| Transition::push(Refuses))];
    let error = run(Screens::new(base), 3).unwrap_err();
    assert!(error.to_string().contains("no level"), "{error}");
}

#[test]
fn the_default_screen_hooks_change_nothing() {
    struct Idle;
    impl Screen for Idle {}
    let report = run(Screens::new(Idle), 5).unwrap();
    assert_eq!(report.ticks, 5);
    assert_eq!(format!("{:?}", Transition::None), "None");
    assert_eq!(format!("{:?}", Transition::Pop), "Pop");
    assert_eq!(format!("{:?}", Transition::Quit), "Quit");
    assert_eq!(format!("{:?}", Transition::push(Idle)), "Push");
    assert_eq!(format!("{:?}", Transition::replace(Idle)), "Replace");
    assert_eq!(format!("{:?}", Transition::reset(Idle)), "Reset");
    // A game that implements nothing draws nothing and digests to zero.
    assert_eq!(run_game(Bare), 0);
}

fn run_game(game: impl Game) -> u64 {
    App::new("bare")
        .mode(RunMode::Headless)
        .ticks(Some(2))
        .run(game)
        .map_or(u64::MAX, |report| report.digest)
}
