//! Timers and cooldowns: the accessors a game reads between steps.

use renew_world::prelude::*;

#[test]
fn a_timer_reports_how_far_along_it_is() {
    let mut timer = Timer::once(4);
    assert_eq!(timer.duration(), 4);
    assert_eq!(timer.elapsed(), 0);
    assert_eq!(timer.remaining(), 4);
    assert_eq!(timer.fraction(), Fixed::ZERO);
    assert!(!timer.tick());
    assert!(!timer.tick());
    assert_eq!(timer.elapsed(), 2);
    assert_eq!(timer.remaining(), 2);
    assert_eq!(timer.fraction(), Fixed::from_ratio(1, 2));
    assert!(!timer.tick());
    assert!(timer.tick());
    assert!(timer.finished());
    assert_eq!(timer.remaining(), 0);
    assert_eq!(timer.fraction(), Fixed::ONE);
    assert!(!timer.tick(), "a finished one-shot timer stays quiet");
}

#[test]
fn a_zero_length_timer_completes_on_its_first_step() {
    let mut timer = Timer::once(0);
    assert_eq!(timer.fraction(), Fixed::ONE);
    assert_eq!(timer.remaining(), 0);
    assert!(!timer.finished());
    assert!(timer.tick());
    assert!(timer.finished());
}

#[test]
fn a_timer_can_be_reset_stretched_and_paused() {
    let mut timer = Timer::repeating(3);
    assert!(!timer.is_paused());
    timer.set_paused(true);
    assert!(timer.is_paused());
    assert!(!timer.tick());
    assert_eq!(timer.elapsed(), 0, "a paused timer counts nothing");
    timer.set_paused(false);
    assert!(!timer.tick());
    assert!(!timer.tick());
    timer.reset();
    assert_eq!(timer.elapsed(), 0);
    assert!(!timer.tick());
    timer.set_duration(2);
    assert!(timer.tick(), "the steps already counted are kept");
    assert_eq!(timer.elapsed(), 0, "and a repeating timer starts over");
}

#[test]
fn a_cooldown_can_be_asked_how_long_is_left_and_opened_early() {
    let mut cooldown = Cooldown::new();
    assert!(cooldown.ready(0));
    assert_eq!(cooldown.remaining(0), 0);
    assert!(cooldown.try_trigger(5, 10));
    assert!(!cooldown.try_trigger(6, 10), "closed: left alone");
    assert_eq!(cooldown.remaining(6), 9);
    assert!(!cooldown.ready(14));
    assert!(cooldown.ready(15));
    cooldown.reset();
    assert!(cooldown.ready(0));
    assert_eq!(cooldown.remaining(3), 0);
}
