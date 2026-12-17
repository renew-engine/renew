//! A stack of screens: a title menu, the game, a pause overlay on top
//! of it — each its own type, switched by returning a [`Transition`].
//!
//! [`Screens`] is a [`Game`]. It forwards every hook to the screen on
//! top of the stack, and to the ones underneath for as long as each
//! screen above says the one below it keeps updating or stays visible.
//! Nothing here is special to the framework: a game with one mode needs
//! none of it, and a game with its own idea of modes implements [`Game`]
//! itself.
//!
//! ```
//! use renew_app::screens::{Screen, Screens, Transition};
//! use renew_app::{App, AppError, Context, RunMode};
//!
//! struct Title { frames: u32 }
//! struct Playing { ticks: u64 }
//!
//! impl Screen for Title {
//!     fn update(&mut self, _ctx: &mut Context, _dt: f32) -> Result<Transition, AppError> {
//!         self.frames += 1;
//!         // After three frames of title, the game replaces it.
//!         Ok(if self.frames == 3 {
//!             Transition::replace(Playing { ticks: 0 })
//!         } else {
//!             Transition::None
//!         })
//!     }
//! }
//!
//! impl Screen for Playing {
//!     fn fixed_update(&mut self, _ctx: &mut Context) -> Result<Transition, AppError> {
//!         self.ticks += 1;
//!         Ok(if self.ticks == 10 { Transition::Quit } else { Transition::None })
//!     }
//! }
//!
//! let report = App::new("screens")
//!     .mode(RunMode::Headless)
//!     .ticks(Some(100))
//!     .run(Screens::new(Title { frames: 0 }))
//!     .unwrap();
//! // Three ticks under the title, ten in the game, then it quit.
//! assert_eq!(report.ticks, 13);
//! ```

use crate::context::Context;
use crate::error::AppError;
use crate::event::Event;
use crate::game::Game;

/// What a screen asks of the stack when one of its hooks returns.
///
/// `Pop` and `Replace` act on **the screen that returned them**: a game
/// screen under a heads-up overlay that replaces itself takes the
/// overlay with it (each screen above leaves first, top down). A
/// transition from a screen that an earlier transition of the same hook
/// already removed is dropped.
pub enum Transition {
    /// Stay as we are.
    None,
    /// Put a screen on top of the stack. The current top is paused, not
    /// left.
    Push(Box<dyn Screen>),
    /// Leave this screen (and every screen above it); the one below
    /// resumes. Popping the last screen ends the run.
    Pop,
    /// Leave this screen (and every screen above it) and put this one in
    /// its place.
    Replace(Box<dyn Screen>),
    /// Leave every screen and start over with this one.
    Reset(Box<dyn Screen>),
    /// End the run.
    Quit,
}

impl Transition {
    /// [`Transition::Push`] without the box.
    #[must_use]
    pub fn push(screen: impl Screen) -> Self {
        Self::Push(Box::new(screen))
    }

    /// [`Transition::Replace`] without the box.
    #[must_use]
    pub fn replace(screen: impl Screen) -> Self {
        Self::Replace(Box::new(screen))
    }

    /// [`Transition::Reset`] without the box.
    #[must_use]
    pub fn reset(screen: impl Screen) -> Self {
        Self::Reset(Box::new(screen))
    }
}

impl core::fmt::Debug for Transition {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::None => "None",
            Self::Push(_) => "Push",
            Self::Pop => "Pop",
            Self::Replace(_) => "Replace",
            Self::Reset(_) => "Reset",
            Self::Quit => "Quit",
        })
    }
}

/// One mode of a game: a menu, a level, an overlay.
///
/// The hooks mirror [`Game`]'s. The ones that can change what is on
/// screen return a [`Transition`], applied as soon as the hook returns —
/// for `fixed_update`, before the next tick.
pub trait Screen: 'static {
    /// The screen joined the stack.
    ///
    /// # Errors
    ///
    /// Whatever stops the screen from starting; the run ends.
    fn enter(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        let _ = ctx;
        Ok(())
    }

    /// The screen left the stack.
    fn exit(&mut self, ctx: &mut Context) {
        let _ = ctx;
    }

    /// Another screen was pushed on top of this one.
    fn pause(&mut self, ctx: &mut Context) {
        let _ = ctx;
    }

    /// The screen above this one left; this one is on top again.
    fn resume(&mut self, ctx: &mut Context) {
        let _ = ctx;
    }

    /// Something happened. See [`Game::event`].
    fn event(&mut self, ctx: &mut Context, event: &Event) -> Transition {
        let _ = (ctx, event);
        Transition::None
    }

    /// One deterministic tick. See [`Game::fixed_update`].
    ///
    /// # Errors
    ///
    /// Whatever makes continuing impossible.
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<Transition, AppError> {
        let _ = ctx;
        Ok(Transition::None)
    }

    /// Once per frame. See [`Game::update`].
    ///
    /// # Errors
    ///
    /// Whatever makes continuing impossible.
    fn update(&mut self, ctx: &mut Context, dt: f32) -> Result<Transition, AppError> {
        let _ = (ctx, dt);
        Ok(Transition::None)
    }

    /// Draw. See [`Game::render`].
    ///
    /// # Errors
    ///
    /// Whatever makes continuing impossible.
    fn render(&mut self, ctx: &mut Context, alpha: f32) -> Result<(), AppError> {
        let _ = (ctx, alpha);
        Ok(())
    }

    /// Whether the screen *below* this one keeps receiving events,
    /// ticks and updates while this one is on top. `false` for a pause
    /// menu, `true` for a heads-up overlay.
    fn updates_below(&self) -> bool {
        false
    }

    /// Whether the screen *below* this one is still drawn, before this
    /// one. Screens that draw together must draw into something shared
    /// that is submitted once — a renderer's frame, a canvas — because a
    /// target is presented once per frame.
    fn draws_below(&self) -> bool {
        false
    }

    /// This screen's share of the run's digest. See [`Game::digest`].
    fn digest(&self, ctx: &Context) -> u64 {
        let _ = ctx;
        0
    }
}

/// A [`Game`] made of a stack of [`Screen`]s.
pub struct Screens {
    stack: Vec<Box<dyn Screen>>,
    /// An identity for each screen on the stack, parallel to `stack`, so
    /// a transition acts on the screen that asked for it.
    ids: Vec<u64>,
    next_id: u64,
    /// Transitions returned during the current hook, with the identity
    /// of the screen that returned each, applied after it.
    pending: Vec<(u64, Transition)>,
}

impl core::fmt::Debug for Screens {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Screens")
            .field("depth", &self.stack.len())
            .finish_non_exhaustive()
    }
}

impl Screens {
    /// A stack that starts with one screen.
    #[must_use]
    pub fn new(first: impl Screen) -> Self {
        Self {
            stack: vec![Box::new(first)],
            ids: vec![0],
            next_id: 1,
            pending: Vec::new(),
        }
    }

    /// How many screens are on the stack.
    #[must_use]
    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    /// The index of the lowest screen a hook reaches: the top one, and
    /// each one below for as long as the screen above it says so.
    fn lowest(&self, reaches_below: impl Fn(&dyn Screen) -> bool) -> usize {
        let mut index = self.stack.len().saturating_sub(1);
        while index > 0
            && self
                .stack
                .get(index)
                .is_some_and(|screen| reaches_below(screen.as_ref()))
        {
            index -= 1;
        }
        index
    }

    /// Make every transition the last hook returned, in order. A
    /// transition from a screen an earlier one already removed is
    /// dropped with it.
    fn apply(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        // Taken, so a screen's `enter` or `exit` cannot queue into the
        // list being drained; handed back to keep its capacity.
        let mut pending = core::mem::take(&mut self.pending);
        let mut outcome = Ok(());
        for (asker, transition) in pending.drain(..) {
            if outcome.is_ok()
                && let Some(index) = self.ids.iter().position(|id| *id == asker)
            {
                outcome = self.make(ctx, index, transition);
            }
        }
        self.pending = pending;
        outcome
    }

    /// Put a screen on top.
    fn push(&mut self, ctx: &mut Context, mut screen: Box<dyn Screen>) -> Result<(), AppError> {
        screen.enter(ctx)?;
        self.stack.push(screen);
        self.ids.push(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        Ok(())
    }

    /// Remove the screen at `index` and every screen above it, top down.
    fn truncate(&mut self, ctx: &mut Context, index: usize) {
        while self.stack.len() > index
            && let Some(mut top) = self.stack.pop()
        {
            top.exit(ctx);
            self.ids.pop();
        }
    }

    /// Make one transition asked for by the screen at `index`. `Pop` and
    /// `Replace` act on that screen — and so on every screen above it,
    /// which it was carrying — not on whatever happens to be on top.
    fn make(
        &mut self,
        ctx: &mut Context,
        index: usize,
        transition: Transition,
    ) -> Result<(), AppError> {
        match transition {
            Transition::None => {}
            Transition::Push(screen) => {
                if let Some(top) = self.stack.last_mut() {
                    top.pause(ctx);
                }
                self.push(ctx, screen)?;
            }
            Transition::Pop => {
                self.truncate(ctx, index);
                match self.stack.last_mut() {
                    Some(below) => below.resume(ctx),
                    None => ctx.quit(),
                }
            }
            Transition::Replace(screen) => {
                self.truncate(ctx, index);
                self.push(ctx, screen)?;
            }
            Transition::Reset(screen) => {
                self.truncate(ctx, 0);
                self.push(ctx, screen)?;
            }
            Transition::Quit => ctx.quit(),
        }
        Ok(())
    }
}

impl Game for Screens {
    fn init(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        // `new` gave the stack its first screen.
        self.stack
            .first_mut()
            .map_or(Ok(()), |first| first.enter(ctx))
    }

    fn event(&mut self, ctx: &mut Context, event: &Event) {
        let from = self.lowest(Screen::updates_below);
        for (screen, id) in self.stack.iter_mut().zip(&self.ids).skip(from) {
            let transition = screen.event(ctx, event);
            self.pending.push((*id, transition));
        }
        if let Err(error) = self.apply(ctx) {
            ctx.fail(error);
        }
    }

    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        let from = self.lowest(Screen::updates_below);
        for (screen, id) in self.stack.iter_mut().zip(&self.ids).skip(from) {
            let transition = screen.fixed_update(ctx)?;
            self.pending.push((*id, transition));
        }
        self.apply(ctx)
    }

    fn update(&mut self, ctx: &mut Context, dt: f32) -> Result<(), AppError> {
        let from = self.lowest(Screen::updates_below);
        for (screen, id) in self.stack.iter_mut().zip(&self.ids).skip(from) {
            let transition = screen.update(ctx, dt)?;
            self.pending.push((*id, transition));
        }
        self.apply(ctx)
    }

    fn render(&mut self, ctx: &mut Context, alpha: f32) -> Result<(), AppError> {
        let from = self.lowest(Screen::draws_below);
        for screen in self.stack.iter_mut().skip(from) {
            screen.render(ctx, alpha)?;
        }
        Ok(())
    }

    fn shutdown(&mut self, ctx: &mut Context) {
        self.truncate(ctx, 0);
    }

    fn digest(&self, ctx: &Context) -> u64 {
        // FNV-1a over the depth and every screen's digest, bottom up.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut absorb = |value: u64| {
            for byte in value.to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        absorb(u64::try_from(self.stack.len()).unwrap_or(u64::MAX));
        for screen in &self.stack {
            absorb(screen.digest(ctx));
        }
        hash
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::{App, RunMode};

    type Log = Rc<RefCell<Vec<String>>>;
    /// "On this tick of the screen's life, ask for this."
    type Cue = (u32, fn(&Log) -> Transition);

    /// A screen that writes down what happens to it and follows a
    /// script: on tick `n` of its own life, return the scripted
    /// transition.
    struct Scripted {
        name: &'static str,
        log: Log,
        ticks: u32,
        overlay: bool,
        script: Vec<Cue>,
    }

    impl Scripted {
        fn new(name: &'static str, log: &Log) -> Self {
            Self {
                name,
                log: Rc::clone(log),
                ticks: 0,
                overlay: false,
                script: Vec::new(),
            }
        }

        fn at(mut self, tick: u32, make: fn(&Log) -> Transition) -> Self {
            self.script.push((tick, make));
            self
        }

        fn note(&self, what: &str) {
            self.log.borrow_mut().push(format!("{} {what}", self.name));
        }
    }

    impl Screen for Scripted {
        fn enter(&mut self, _ctx: &mut Context) -> Result<(), AppError> {
            self.note("enter");
            Ok(())
        }
        fn exit(&mut self, _ctx: &mut Context) {
            self.note("exit");
        }
        fn pause(&mut self, _ctx: &mut Context) {
            self.note("pause");
        }
        fn resume(&mut self, _ctx: &mut Context) {
            self.note("resume");
        }
        fn fixed_update(&mut self, _ctx: &mut Context) -> Result<Transition, AppError> {
            self.ticks += 1;
            self.note(&format!("tick {}", self.ticks));
            let due = self.script.iter().find(|(tick, _)| *tick == self.ticks);
            Ok(due.map_or(Transition::None, |(_, make)| make(&self.log)))
        }
        fn updates_below(&self) -> bool {
            self.overlay
        }
        fn digest(&self, _ctx: &Context) -> u64 {
            u64::from(self.ticks)
        }
    }

    fn run(first: Scripted, ticks: u64) -> crate::RunReport {
        App::new("screens")
            .mode(RunMode::Headless)
            .ticks(Some(ticks))
            .run(Screens::new(first))
            .unwrap()
    }

    #[test]
    fn push_pauses_pop_resumes_and_only_the_top_screen_ticks() {
        let log: Log = Rc::default();
        let game = Scripted::new("game", &log).at(2, |log| {
            Transition::push(Scripted::new("menu", log).at(2, |_| Transition::Pop))
        });
        let report = run(game, 5);
        assert_eq!(report.ticks, 5);
        assert_eq!(
            *log.borrow(),
            [
                "game enter",
                "game tick 1",
                "game tick 2",
                "game pause",
                "menu enter",
                "menu tick 1",
                "menu tick 2",
                "menu exit",
                "game resume",
                "game tick 3",
                "game exit",
            ]
        );
    }

    #[test]
    fn an_overlay_lets_the_screen_below_keep_ticking_bottom_first() {
        let log: Log = Rc::default();
        let game = Scripted::new("game", &log).at(1, |log| {
            let mut hud = Scripted::new("hud", log);
            hud.overlay = true;
            Transition::push(hud)
        });
        run(game, 3);
        let seen = log.borrow();
        assert_eq!(
            seen.get(4..8).unwrap_or(&[]),
            ["game tick 2", "hud tick 1", "game tick 3", "hud tick 2"]
        );
    }

    #[test]
    fn replace_and_reset_leave_what_they_remove_and_the_last_pop_quits() {
        let log: Log = Rc::default();
        let first = Scripted::new("a", &log).at(1, |log| {
            Transition::push(Scripted::new("b", log).at(1, |log| {
                Transition::reset(Scripted::new("c", log).at(1, |log| {
                    Transition::replace(Scripted::new("d", log).at(2, |_| Transition::Pop))
                }))
            }))
        });
        let report = run(first, 50);
        assert_eq!(report.ticks, 5, "the last pop ended the run");
        assert_eq!(
            *log.borrow(),
            [
                "a enter", "a tick 1", "a pause", "b enter", "b tick 1", "b exit", "a exit",
                "c enter", "c tick 1", "c exit", "d enter", "d tick 1", "d tick 2", "d exit",
            ]
        );
    }

    #[test]
    fn a_screen_under_an_overlay_replaces_itself_not_the_overlay() {
        let log: Log = Rc::default();
        let game = Scripted::new("game", &log)
            .at(1, |log| {
                let mut hud = Scripted::new("hud", log);
                hud.overlay = true;
                Transition::push(hud)
            })
            .at(3, |log| Transition::replace(Scripted::new("over", log)));
        run(game, 5);
        assert_eq!(
            *log.borrow(),
            [
                "game enter",
                "game tick 1",
                "game pause",
                "hud enter",
                "game tick 2",
                "hud tick 1",
                "game tick 3",
                // The game asked: it leaves, and the overlay it carried
                // leaves first. The hud's own tick-2 answer is dropped.
                "hud tick 2",
                "hud exit",
                "game exit",
                "over enter",
                "over tick 1",
                "over tick 2",
                "over exit",
            ]
        );
    }

    #[test]
    fn a_screen_under_an_overlay_pops_itself_and_what_it_carried() {
        let log: Log = Rc::default();
        let base = Scripted::new("base", &log).at(1, |log| {
            Transition::push(
                Scripted::new("game", log)
                    .at(1, |log| {
                        let mut hud = Scripted::new("hud", log);
                        hud.overlay = true;
                        Transition::push(hud)
                    })
                    .at(2, |_| Transition::Pop),
            )
        });
        run(base, 4);
        let seen = log.borrow();
        let tail: Vec<&str> = seen.iter().skip(7).map(String::as_str).collect();
        assert_eq!(
            tail,
            [
                "game tick 2",
                "hud tick 1",
                "hud exit",
                "game exit",
                "base resume",
                "base tick 2",
                "base exit",
            ]
        );
    }

    /// Every hook left to its default.
    struct Plain;
    impl Screen for Plain {}

    /// Draws, and lets the screen below draw first.
    struct Glass(Log);
    impl Screen for Glass {
        fn render(&mut self, _ctx: &mut Context, _alpha: f32) -> Result<(), AppError> {
            self.0.borrow_mut().push("glass render".to_string());
            Ok(())
        }
        fn draws_below(&self) -> bool {
            true
        }
    }

    /// Cannot draw.
    struct Broken;
    impl Screen for Broken {
        fn render(&mut self, _ctx: &mut Context, _alpha: f32) -> Result<(), AppError> {
            Err(AppError::msg("no paint"))
        }
    }

    /// Will not start.
    struct Refuses;
    impl Screen for Refuses {
        fn enter(&mut self, _ctx: &mut Context) -> Result<(), AppError> {
            Err(AppError::msg("no level"))
        }
    }

    /// Answers every event by pushing a screen that will not start.
    struct Eager;
    impl Screen for Eager {
        fn event(&mut self, _ctx: &mut Context, _event: &Event) -> Transition {
            Transition::push(Refuses)
        }
    }

    fn context() -> crate::runner::Runner<()> {
        let mut runner = App::new("screens")
            .mode(RunMode::Headless)
            .into_runner(|_| Ok(()))
            .unwrap();
        runner.startup().unwrap();
        runner
    }

    /// Make `transition` as if the screen with identity `id` asked.
    fn ask(screens: &mut Screens, ctx: &mut Context, id: u64, transition: Transition) {
        screens.pending.push((id, transition));
        screens.apply(ctx).unwrap();
    }

    #[test]
    fn screens_with_default_hooks_are_paused_resumed_and_drawn_where_the_stack_says() {
        let mut runner = context();
        let ctx = &mut runner.ctx;
        let log: Log = Rc::default();
        let mut screens = Screens::new(Plain);
        screens.init(ctx).unwrap();
        ask(
            &mut screens,
            ctx,
            0,
            Transition::push(Glass(Rc::clone(&log))),
        );
        // Glass draws below: the plain screen draws first, then the glass.
        screens.render(ctx, 0.5).unwrap();
        assert_eq!(*log.borrow(), ["glass render"]);
        // A plain screen on top draws alone and keeps the rest still.
        ask(&mut screens, ctx, 1, Transition::push(Plain));
        screens.render(ctx, 0.5).unwrap();
        screens.fixed_update(ctx).unwrap();
        assert_eq!(log.borrow().len(), 1);
        ask(&mut screens, ctx, 2, Transition::Pop);
        ask(&mut screens, ctx, 1, Transition::Pop);
        assert_eq!(screens.depth(), 1);
        assert!(!ctx.quit_requested());
        // A screen that cannot draw fails the frame.
        ask(&mut screens, ctx, 0, Transition::push(Broken));
        let error = screens.render(ctx, 0.5).unwrap_err();
        assert!(error.to_string().contains("no paint"), "{error}");
    }

    #[test]
    fn a_screen_an_event_pushed_that_will_not_start_fails_the_run() {
        let mut runner = context();
        let ctx = &mut runner.ctx;
        let mut screens = Screens::new(Eager);
        screens.init(ctx).unwrap();
        screens.event(ctx, &Event::Resumed);
        let failure = ctx.failure.take().map(|error| error.to_string());
        assert!(
            failure
                .as_deref()
                .is_some_and(|text| text.contains("no level")),
            "{failure:?}"
        );
        assert_eq!(screens.depth(), 1, "the eager screen stays");
    }
}
