//! The schedule: stage names, ordering, conditions, sets, states and probes.

use std::cell::RefCell;
use std::rc::Rc;

use renew_world::prelude::*;
use renew_world::{ScheduleError, SetConfig, State, SystemProbe};

type Log = Rc<RefCell<Vec<&'static str>>>;

fn log() -> Log {
    Rc::new(RefCell::new(Vec::new()))
}

fn pusher(log: &Log, name: &'static str) -> impl FnMut(&mut World) + 'static {
    let log = Rc::clone(log);
    move |_| log.borrow_mut().push(name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Menu,
    Play,
    Pause,
}
renew_world::encode_enum!(Mode { Menu = 0, Play = 1, Pause = 2 });

component! { #[derive(Debug, PartialEq)] pub struct Ping(pub u8); }

#[test]
fn stages_have_names_and_run_in_declared_order() {
    let names: Vec<_> = Stage::ALL.iter().map(|stage| stage.name()).collect();
    assert_eq!(
        names,
        [
            "startup",
            "first",
            "pre-update",
            "fixed-update",
            "update",
            "post-update",
            "last"
        ]
    );
}

#[test]
fn before_puts_a_system_ahead_of_the_one_it_names() {
    let mut schedule = Schedule::new();
    let log = log();
    schedule.add_system(Stage::Update, pusher(&log, "a").named("a"));
    schedule.add_system(Stage::Update, pusher(&log, "b").named("b").before("a"));
    assert_eq!(schedule.order(Stage::Update), Ok(vec!["b", "a"]));
    let mut world = World::new();
    assert!(schedule.run(&mut world).is_ok());
    assert_eq!(*log.borrow(), vec!["b", "a"]);
}

#[test]
fn a_function_is_named_by_its_own_name() {
    fn movement(_: &mut World) {}
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::Update, movement);
    assert_eq!(schedule.order(Stage::Update), Ok(vec!["movement"]));
}

#[test]
fn a_loop_and_a_misspelling_are_reported_in_words() {
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::Last, (|_: &mut World| {}).named("x").after("y"));
    schedule.add_system(Stage::Last, (|_: &mut World| {}).named("y").after("x"));
    let Err(cycle) = schedule.order(Stage::Last) else {
        panic!("the constraints loop");
    };
    assert!(matches!(
        cycle,
        ScheduleError::OrderingCycle {
            stage: Stage::Last,
            ..
        }
    ));
    assert_eq!(
        cycle.to_string(),
        "the ordering constraints of stage last loop through system x"
    );

    let mut schedule = Schedule::new();
    schedule.add_system(
        Stage::Last,
        (|_: &mut World| {}).named("x").after("nothing"),
    );
    let Err(unknown) = schedule.run(&mut World::new()) else {
        panic!("the label names nothing");
    };
    assert_eq!(
        unknown,
        ScheduleError::UnknownLabel {
            system: "x",
            label: "nothing"
        }
    );
    assert_eq!(
        unknown.to_string(),
        "x is ordered against `nothing`, which names no system or set"
    );
}

#[test]
fn a_set_constraint_naming_nothing_is_refused_too() {
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::Update, (|_: &mut World| {}).named("a").in_set("s"));
    schedule.configure_set(Stage::Update, "s", SetConfig::new().before("typo"));
    assert_eq!(
        schedule.order(Stage::Update),
        Err(ScheduleError::UnknownLabel {
            system: "s",
            label: "typo"
        })
    );
}

#[test]
fn a_set_orders_and_gates_all_its_members() {
    let log = log();
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::Update, pusher(&log, "late").named("late"));
    schedule.add_system(
        Stage::Update,
        pusher(&log, "m1").named("m1").in_set("members"),
    );
    schedule.add_system(
        Stage::Update,
        pusher(&log, "m2").named("m2").in_set("members"),
    );
    schedule.add_system(Stage::Update, pusher(&log, "early").named("early"));
    schedule.configure_set(
        Stage::Update,
        "members",
        SetConfig::new()
            .after("early")
            .before("late")
            .run_if(|world| world.tick() >= 1),
    );
    assert_eq!(
        schedule.order(Stage::Update),
        Ok(vec!["early", "m1", "m2", "late"])
    );
    let mut world = World::new();
    assert!(schedule.run_frame(&mut world, 2).is_ok());
    assert_eq!(
        *log.borrow(),
        vec!["early", "late", "early", "m1", "m2", "late"],
        "the set is gated off on tick zero"
    );
}

#[test]
fn a_system_can_be_switched_off_by_name_or_set() {
    let log = log();
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::Update, pusher(&log, "a").named("a").in_set("g"));
    schedule.add_system(Stage::Update, pusher(&log, "b").named("b").in_set("g"));
    assert_eq!(schedule.set_system_enabled("g", false), 2);
    assert_eq!(schedule.set_system_enabled("nobody", false), 0);
    let mut world = World::new();
    assert!(schedule.run(&mut world).is_ok());
    assert!(log.borrow().is_empty());
    assert_eq!(schedule.set_system_enabled("a", true), 1);
    assert!(schedule.run(&mut world).is_ok());
    assert_eq!(*log.borrow(), vec!["a"]);
}

#[test]
fn run_conditions_gate_a_system() {
    let log = log();
    let mut schedule = Schedule::new();
    let mut world = World::new();
    world.add_event::<Ping>();
    schedule.add_system(
        Stage::Update,
        pusher(&log, "resource")
            .run_if(resource_exists::<Mode>())
            .named("resource"),
    );
    schedule.add_system(
        Stage::Update,
        pusher(&log, "event")
            .run_if(on_event::<Ping>())
            .named("event"),
    );
    schedule.add_system(
        Stage::Update,
        pusher(&log, "every").run_if(every(2)).named("every"),
    );
    schedule.add_system(
        Stage::Update,
        pusher(&log, "never").run_if(every(0)).named("never"),
    );
    schedule.add_system(
        Stage::Update,
        pusher(&log, "not")
            .run_if(not(resource_exists::<Mode>()))
            .named("not"),
    );
    assert!(schedule.run(&mut world).is_ok());
    assert_eq!(*log.borrow(), vec!["every", "not"]);

    log.borrow_mut().clear();
    world.insert_resource(Mode::Menu);
    world.send(Ping(1));
    assert!(schedule.run(&mut world).is_ok());
    assert_eq!(*log.borrow(), vec!["resource", "event"]);
}

#[derive(Default)]
struct Recorder(Rc<RefCell<Vec<String>>>);

impl SystemProbe for Recorder {
    fn begin(&mut self, stage: &'static str, system: &'static str) {
        self.0.borrow_mut().push(format!("begin {stage}/{system}"));
    }
    fn end(&mut self, stage: &'static str, system: &'static str) {
        self.0.borrow_mut().push(format!("end {stage}/{system}"));
    }
}

#[test]
fn a_probe_sees_each_system_begin_and_end_and_can_be_taken_back() {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut schedule = Schedule::new();
    schedule.add_system(Stage::First, (|_: &mut World| {}).named("one"));
    schedule.add_system(Stage::Last, (|_: &mut World| {}).named("two"));
    schedule.set_probe(Box::new(Recorder(Rc::clone(&seen))));
    let mut world = World::new();
    assert!(schedule.run(&mut world).is_ok());
    assert_eq!(
        *seen.borrow(),
        vec![
            "begin first/one",
            "end first/one",
            "begin last/two",
            "end last/two"
        ]
    );
    assert!(schedule.take_probe().is_some());
    assert!(schedule.take_probe().is_none());
    seen.borrow_mut().clear();
    assert!(schedule.run(&mut world).is_ok());
    assert!(seen.borrow().is_empty());
}

#[test]
fn states_run_exit_then_enter_and_report_what_is_queued() {
    let log = log();
    let mut schedule = Schedule::new();
    let mut world = World::new();
    assert!(schedule.add_state(&mut world, "mode", Mode::Menu).is_ok());
    schedule.on_enter(Mode::Menu, pusher(&log, "enter menu").named("em"));
    schedule.on_exit(Mode::Menu, pusher(&log, "exit menu").named("xm"));
    schedule.on_enter(Mode::Play, pusher(&log, "enter play").named("ep"));
    schedule.add_system(
        Stage::Update,
        pusher(&log, "playing")
            .named("p")
            .run_if(in_state(Mode::Play)),
    );
    assert!(schedule.run(&mut world).is_ok());
    assert_eq!(*log.borrow(), vec!["enter menu"]);
    assert_eq!(world.state::<Mode>(), Some(Mode::Menu));

    world.set_state(Mode::Menu);
    world.set_state(Mode::Play);
    world.set_state(Mode::Pause);
    {
        let state = world.resource::<State<Mode>>();
        let state = state.as_deref();
        assert!(state.is_some_and(|state| state.is(Mode::Menu)));
        assert_eq!(
            state.map(|state| state.queued().to_vec()),
            Some(vec![Mode::Menu, Mode::Play, Mode::Pause])
        );
    }
    log.borrow_mut().clear();
    assert!(schedule.run(&mut world).is_ok());
    assert_eq!(
        *log.borrow(),
        vec!["exit menu", "enter play"],
        "a request for the current state is a no-op; the rest follow in order"
    );
    assert_eq!(world.state::<Mode>(), Some(Mode::Pause));

    world.set_state(Mode::Play);
    log.borrow_mut().clear();
    assert!(schedule.run(&mut world).is_ok());
    assert_eq!(*log.borrow(), vec!["enter play", "playing"]);
}

#[test]
fn a_state_whose_resource_is_gone_makes_no_transition() {
    let log = log();
    let mut schedule = Schedule::new();
    let mut world = World::new();
    assert!(schedule.add_state(&mut world, "mode", Mode::Menu).is_ok());
    schedule.on_enter(Mode::Menu, pusher(&log, "enter menu").named("em"));
    world.remove_resource::<State<Mode>>();
    assert!(schedule.run(&mut world).is_ok());
    assert!(log.borrow().is_empty());
    assert_eq!(world.state::<Mode>(), None);
}

#[test]
fn a_state_keeps_a_value_the_world_already_holds() {
    let mut schedule = Schedule::new();
    let mut world = World::new();
    assert!(schedule.add_state(&mut world, "mode", Mode::Menu).is_ok());
    world.set_state(Mode::Play);
    assert!(schedule.add_state(&mut world, "mode", Mode::Pause).is_ok());
    assert_eq!(world.state::<Mode>(), Some(Mode::Menu));
    assert_eq!(
        world.resource::<State<Mode>>().map(|s| s.queued().len()),
        Some(1)
    );
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "no state of type")]
fn requesting_a_state_nobody_added_is_a_contract_violation() {
    World::new().set_state(Mode::Play);
}

#[test]
fn an_exit_system_that_removes_the_state_leaves_the_switch_undone() {
    let log = log();
    let mut schedule = Schedule::new();
    let mut world = World::new();
    assert!(schedule.add_state(&mut world, "mode", Mode::Menu).is_ok());
    schedule.on_exit(
        Mode::Menu,
        (|world: &mut World| {
            world.remove_resource::<State<Mode>>();
        })
        .named("drop"),
    );
    schedule.on_enter(Mode::Play, pusher(&log, "enter play").named("ep"));
    assert!(schedule.run(&mut world).is_ok());
    world.set_state(Mode::Play);
    assert!(schedule.run(&mut world).is_ok());
    assert_eq!(world.state::<Mode>(), None);
    assert_eq!(
        *log.borrow(),
        vec!["enter play"],
        "the enter hooks still run"
    );
}
