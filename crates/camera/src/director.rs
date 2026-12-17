//! The director: choosing which rig is on air and blending when the
//! choice changes.

use crate::smooth::smoothstep;
use crate::{Shot, ShotMixer};

/// How to get from one rig's picture to another's.
///
/// `from` and `to` name rigs by the ids the caller submits them under;
/// `None` matches any rig. When several rules match a switch, the most
/// specific wins: both ends named, then only `to`, then only `from`,
/// then neither.
#[derive(Clone, Copy, Debug)]
pub struct BlendRule {
    /// The rig being left, or any.
    pub from: Option<u32>,
    /// The rig being switched to, or any.
    pub to: Option<u32>,
    /// Length of the cross-fade, seconds. Zero is a cut.
    pub duration: f32,
    /// Shape of the cross-fade: any function mapping 0 to 0 and 1 to 1.
    pub ease: fn(f32) -> f32,
}

/// Picks the live rig by priority and keeps the picture continuous
/// across switches.
///
/// Each frame the game submits the shot of every rig that currently
/// wants the screen, with a priority — the gameplay camera at 0, an
/// aiming camera at 10 while the trigger is held, a cut-scene camera at
/// 100 while it plays. The highest priority is on air; a tie stays with
/// whichever is already live. When the live rig changes, the director
/// cross-fades from the picture it was showing according to its blend
/// rules. A rig that stops submitting simply drops out.
///
/// ```
/// use renew_camera::{Director, Shot, View};
/// use renew_math::Vec3;
///
/// let gameplay = Shot::new(View::look_at(Vec3::ZERO, Vec3::new(0.0, 0.0, 5.0)), 1.0);
/// let aiming = Shot::new(View::look_at(Vec3::new(1.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 5.0)), 0.6);
/// let mut director = Director::new(0.5);
///
/// director.submit(1, 0, gameplay);
/// assert_eq!(director.update(0.016), Some(gameplay));
///
/// // The aiming rig asks for the screen: a half-second blend begins.
/// director.submit(1, 0, gameplay);
/// director.submit(2, 10, aiming);
/// let mixed = director.update(0.25).unwrap();
/// assert!(director.is_blending() && mixed.fov_y < 1.0 && mixed.fov_y > 0.6);
/// assert_eq!(director.live(), Some(2));
/// ```
#[derive(Clone, Debug)]
pub struct Director {
    /// Cross-fade length when no rule matches a switch, seconds.
    pub default_duration: f32,
    /// Cross-fade shape when no rule matches a switch.
    pub default_ease: fn(f32) -> f32,
    rules: Vec<BlendRule>,
    best: Option<(u32, i32, Shot)>,
    live: Option<u32>,
    mixer: ShotMixer,
}

impl Director {
    /// A director that cross-fades over `default_duration` seconds
    /// with a smoothstep unless a rule says otherwise.
    #[must_use]
    pub fn new(default_duration: f32) -> Self {
        Self {
            default_duration,
            default_ease: smoothstep,
            rules: Vec::new(),
            best: None,
            live: None,
            mixer: ShotMixer::new(),
        }
    }

    /// Adds a rule for particular switches.
    pub fn add_rule(&mut self, rule: BlendRule) {
        self.rules.push(rule);
    }

    /// Offers a rig's shot for this frame. Call once per frame for
    /// every rig that currently wants the screen, before
    /// [`Director::update`].
    pub fn submit(&mut self, id: u32, priority: i32, shot: Shot) {
        let wins = match self.best {
            None => true,
            Some((_, best_priority, _)) if priority > best_priority => true,
            // A tie goes to whoever is already on air.
            Some((best_id, best_priority, _)) => {
                priority == best_priority && self.live == Some(id) && best_id != id
            }
        };
        if wins {
            self.best = Some((id, priority, shot));
        }
    }

    /// The rig on air after the last update.
    #[must_use]
    pub fn live(&self) -> Option<u32> {
        self.live
    }

    /// Whether a cross-fade between rigs is in progress.
    #[must_use]
    pub fn is_blending(&self) -> bool {
        self.mixer.is_blending()
    }

    /// Ends any cross-fade at once: the next update shows the live rig
    /// as it is.
    pub fn cut(&mut self) {
        self.mixer.cut();
    }

    /// The cross-fade for a switch from `from` to `to`.
    fn blend_for(&self, from: u32, to: u32) -> (f32, fn(f32) -> f32) {
        let mut chosen = (self.default_duration, self.default_ease);
        let mut best_score = 0u8;
        for rule in &self.rules {
            let from_fits = rule.from.is_none_or(|id| id == from);
            let to_fits = rule.to.is_none_or(|id| id == to);
            if !from_fits || !to_fits {
                continue;
            }
            // Naming the destination counts for more than naming the
            // origin; a later rule of equal weight replaces an earlier.
            let score = 1 + u8::from(rule.from.is_some()) + 2 * u8::from(rule.to.is_some());
            if score >= best_score {
                best_score = score;
                chosen = (rule.duration, rule.ease);
            }
        }
        chosen
    }

    /// Advances by `dt` seconds and returns the shot to render: the
    /// live rig's, or a cross-fade toward it. With nothing submitted
    /// this frame the last picture is held; `None` only before any
    /// rig has ever been submitted.
    pub fn update(&mut self, dt: f32) -> Option<Shot> {
        let Some((id, _, shot)) = self.best.take() else {
            return self.mixer.shown();
        };
        if self.live != Some(id) {
            if let Some(previous) = self.live {
                let (duration, ease) = self.blend_for(previous, id);
                self.mixer.blend(duration, ease);
            }
            self.live = Some(id);
        }
        Some(self.mixer.update(dt, shot))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::View;
    use renew_math::Vec3;

    fn shot(x: f32) -> Shot {
        Shot::new(
            View::look_at(Vec3::new(x, 0.0, 0.0), Vec3::new(x, 0.0, 10.0)),
            1.0,
        )
    }

    #[test]
    fn the_highest_priority_is_live_and_ties_stay_put() {
        let mut director = Director::new(1.0);
        assert_eq!(director.update(0.1), None);
        director.submit(1, 0, shot(0.0));
        director.submit(2, 0, shot(8.0));
        assert_eq!(director.update(0.1), Some(shot(0.0)));
        assert_eq!(director.live(), Some(1));
        // Rig 2 is now offered first, at the same priority: 1 stays.
        director.submit(2, 0, shot(8.0));
        director.submit(1, 0, shot(0.0));
        director.update(0.1);
        assert_eq!(director.live(), Some(1));
        // Nothing submitted: the last picture is held.
        assert_eq!(director.update(0.1), Some(shot(0.0)));
    }

    #[test]
    fn hostile_numbers_never_panic_and_never_poison_the_director() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            0.0,
            -1.0,
            1.0e30,
        ];
        for dt in bad {
            for x in bad {
                let mut director = Director::new(x);
                director.default_ease = |t| 1.0 / (t - 0.5);
                director.add_rule(BlendRule {
                    from: None,
                    to: Some(2),
                    duration: dt,
                    ease: |t| t * f32::NAN,
                });
                assert!(director.update(dt).is_none());
                director.submit(1, i32::MIN, shot(0.0));
                director.update(dt);
                director.submit(2, i32::MAX, shot(8.0));
                director.submit(1, 0, shot(0.0));
                let mixed = director.update(x).unwrap();
                assert!(mixed.view.eye.is_finite(), "{dt} {x}: {mixed:?}");
                director.submit(3, 5, shot(-3.0));
                director.update(dt);
                // Whatever the blend was, a second later the live
                // rig's own shot is on screen... unless the blend was
                // asked to last for ever.
                director.cut();
                director.submit(3, 5, shot(-3.0));
                assert_eq!(director.update(1.0), Some(shot(-3.0)));
            }
        }
    }

    #[test]
    fn switches_blend_by_the_most_specific_rule() {
        let mut director = Director::new(1.0);
        director.default_ease = |t| t;
        director.add_rule(BlendRule {
            from: None,
            to: Some(1),
            duration: 4.0,
            ease: |t| t,
        });
        director.add_rule(BlendRule {
            from: Some(3),
            to: Some(1),
            duration: 0.0,
            ease: |t| t,
        });
        director.submit(1, 0, shot(0.0));
        director.update(0.1);
        // 1 -> 2: the default, one second, linear.
        director.submit(1, 0, shot(0.0));
        director.submit(2, 5, shot(8.0));
        let mixed = director.update(0.25).unwrap();
        assert!((mixed.view.eye.x - 2.0).abs() < 1e-4 && director.is_blending());
        director.submit(2, 5, shot(8.0));
        assert_eq!(director.update(1.0), Some(shot(8.0)));
        // 2 -> 1: the rule for arriving at 1, four seconds.
        director.submit(1, 0, shot(0.0));
        let mixed = director.update(1.0).unwrap();
        assert!(
            (mixed.view.eye.x - 6.0).abs() < 1e-4,
            "{:?}",
            mixed.view.eye
        );
        director.cut();
        director.submit(1, 0, shot(0.0));
        assert_eq!(director.update(0.1), Some(shot(0.0)));
        // 1 -> 3 by default, then 3 -> 1: the exact rule, a cut.
        director.submit(3, 9, shot(-5.0));
        director.update(5.0);
        director.submit(1, 0, shot(0.0));
        assert_eq!(director.update(0.016), Some(shot(0.0)));
        assert!(!director.is_blending());
    }

    #[test]
    fn a_later_rule_that_names_less_does_not_replace_a_more_specific_one() {
        let mut director = Director::new(1.0);
        director.add_rule(BlendRule {
            from: None,
            to: Some(1),
            duration: 4.0,
            ease: |t| t,
        });
        // Added later, but it names neither end: it must not win.
        director.add_rule(BlendRule {
            from: None,
            to: None,
            duration: 0.0,
            ease: |t| t,
        });
        director.submit(2, 0, shot(8.0));
        director.update(0.1);
        director.submit(1, 5, shot(0.0));
        let mixed = director.update(1.0).unwrap();
        assert!(director.is_blending());
        assert!(
            (mixed.view.eye.x - 6.0).abs() < 1e-4,
            "{:?}",
            mixed.view.eye
        );
    }
}
