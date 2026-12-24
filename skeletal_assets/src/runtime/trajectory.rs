//! Where a character has been and where it is about to be, seen from where it
//! is now: what Pose Search holds recorded motion against.
//!
//! A [`Track`] remembers the last seconds of a character. With a [`Heading`],
//! which says where whoever moves it takes it, the seconds ahead follow that
//! way, around its corners and to a stop at its end. Without one the
//! character goes on as it does.

use std::collections::VecDeque;

use glam::{DQuat, DVec3, Quat, Vec3};

/// How long the past is kept and how far ahead is looked, seconds.
const KEPT: f64 = 2.0;
const FURTHEST: f32 = 3.0;
/// Between two places that are kept, and two that are foreseen.
const STEP: f64 = 1.0 / 30.0;
/// The speed of a character is that of its last moments, seconds.
const MOMENT: f64 = 0.1;
/// Nobody moves this fast: it was put somewhere else, m/s.
const LEAP: f64 = 100.0;
/// How fast a body turns to where it goes, radians per second.
const TURN: f32 = 9.0;
/// Slower than this it does not turn, m/s.
const CREEP: f32 = 0.2;

/// Where whoever moves a character says it takes it, in the world.
#[derive(Clone, Debug, PartialEq)]
pub struct Heading {
    /// What it goes through next, nearest first. It stops at the last.
    pub way: Vec<DVec3>,
    /// As fast as it goes, m/s, and how fast it gets there, m/s².
    pub speed: f32,
    pub acceleration: f32,
    /// The way its body faces now, and where it looks if that is not where it
    /// goes.
    pub front: Vec3,
    pub faces: Option<Vec3>,
    /// Away from the ground there: it turns about this.
    pub up: Vec3,
}

impl Default for Heading {
    fn default() -> Self {
        Self {
            way: Vec::new(),
            speed: 0.0,
            acceleration: 0.0,
            front: Vec3::ZERO,
            faces: None,
            up: Vec3::Y,
        }
    }
}

/// Where a character is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stand {
    pub at: DVec3,
    /// Of the object that shows it.
    pub rotation: DQuat,
}

/// A character's last seconds and where it is taken.
#[derive(Clone, Debug, Default)]
pub struct Track {
    clock: f64,
    now: Option<Stand>,
    /// Oldest first, with when it was there.
    past: VecDeque<(f64, Stand)>,
    pub heading: Option<Heading>,
}

/// How fast and which way a character goes over the ground.
///
/// What moves it may do so in steps some frames apart (a far NPC, a physics
/// tick), so it is measured from place to place and not from frame to frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pace {
    /// The last place it was in, and since when.
    at: Option<DVec3>,
    waited: f32,
    /// Between the last two places, seconds. `None` while it stands.
    step: Option<f32>,
    measured: Vec3,
    /// What was measured, evened out.
    velocity: Vec3,
}

impl Pace {
    /// Nearer than this it is in the same place, m.
    const SAME: f64 = 1e-4;
    /// It stands once it stays this much longer than its steps take, and at
    /// least this long, seconds. The first step may take up to [`Self::FIRST`].
    const LATE: f32 = 1.5;
    const SOON: f32 = 0.05;
    const FIRST: f32 = 0.3;
    /// Seconds in which it changes to most of what is measured.
    const EVENS: f32 = 0.1;

    /// The character is at `now`, `seconds` after it was last said.
    pub fn note(&mut self, now: DVec3, seconds: f32) {
        let seconds = seconds.max(0.0);
        self.waited += seconds;
        let Some(before) = self.at.replace(now) else {
            self.waited = 0.0;
            return;
        };
        let moved = (now - before).with_y(0.0);
        if moved.length() > Self::SAME {
            let waited = std::mem::take(&mut self.waited);
            let speed = moved.length() / f64::from(waited);
            // The first step began at some time since it stood.
            let began = self.step.is_some();
            self.step = Some(if began { waited } else { Self::FIRST });
            if speed > LEAP {
                *self = Self {
                    at: Some(now),
                    ..Self::default()
                };
            } else if began {
                self.measured = (moved / f64::from(waited)).as_vec3();
            }
        } else {
            // A slow one adds up until it is somewhere else.
            self.at = Some(before.with_y(now.y));
            let step = self.step.unwrap_or_default();
            if self.waited > (step * Self::LATE).max(Self::SOON) {
                self.step = None;
                self.measured = Vec3::ZERO;
            }
        }
        self.velocity += (self.measured - self.velocity) * (1.0 - (-seconds / Self::EVENS).exp());
        if self.step.is_none() && self.velocity.length() < 0.01 {
            self.velocity = Vec3::ZERO;
        }
    }

    /// In m/s.
    pub fn speed(&self) -> f32 {
        self.velocity.length()
    }

    /// In degrees from the way a character turned by `rotation` faces,
    /// positive to its right. `None` while it hardly moves.
    pub fn direction(&self, rotation: DQuat) -> Option<f32> {
        let seen = rotation.inverse().as_quat() * self.velocity;
        // It faces along z, with x to its left.
        (self.speed() > CREEP).then(|| (-seen.x).atan2(seen.z).to_degrees())
    }
}

/// A moment of a trajectory, seen from the character.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moment {
    pub position: Vec3,
    pub facing: Vec3,
    pub velocity: Vec3,
}

impl Track {
    /// The character is here, `seconds` after it was last said.
    pub fn note(&mut self, now: Stand, seconds: f32) {
        let seconds = f64::from(seconds);
        let leap = |before: Stand| before.at.distance(now.at) > 1.0 + LEAP * seconds;
        if self.now.is_some_and(leap) {
            self.past.clear();
        }
        self.clock += seconds;
        self.now = Some(now);
        let last = self.past.back().map(|&(when, _)| when);
        if last.is_none_or(|when| self.clock - when >= STEP - 1e-6) {
            self.past.push_back((self.clock, now));
        }
        while (self.past.get(1)).is_some_and(|&(when, _)| self.clock - when > KEPT) {
            self.past.pop_front();
        }
    }

    /// Where it was `ago` seconds ago; at first, where it began.
    fn before(&self, ago: f64) -> Option<Stand> {
        let when = self.clock - ago;
        let now = (self.clock, self.now?);
        let after = self.past.partition_point(|&(then, _)| then <= when);
        let Some(&(from, a)) = after
            .checked_sub(1)
            .and_then(|before| self.past.get(before))
        else {
            return Some(self.past.front().map_or(now.1, |&(_, first)| first));
        };
        let &(to, b) = self.past.get(after).unwrap_or(&now);
        let part = if to > from {
            (when - from) / (to - from)
        } else {
            0.0
        };
        Some(Stand {
            at: a.at.lerp(b.at, part),
            rotation: a.rotation.slerp(b.rotation, part),
        })
    }

    /// How it moved in the moment that ended `ago` seconds ago, in the world.
    fn velocity(&self, ago: f64) -> Vec3 {
        let moved = || Some(self.before(ago)?.at - self.before(ago + MOMENT)?.at);
        moved().map_or(Vec3::ZERO, |moved| (moved / MOMENT).as_vec3())
    }

    /// How fast it goes over the ground, m/s.
    pub fn speed(&self) -> f32 {
        self.velocity(0.0).with_y(0.0).length()
    }

    /// The moments at `offsets` seconds from now, those before now negative.
    /// `None` before anything is known of the character.
    pub fn moments(&self, offsets: &[f32]) -> Option<Vec<Moment>> {
        let now = self.now?;
        let last = offsets.iter().copied().fold(0.0, f32::max);
        let ahead = if last > 0.0 {
            self.foresee(now, last)
        } else {
            Vec::new()
        };
        let home = now.rotation.inverse();
        let seen = |at: DVec3, facing: Vec3, velocity: Vec3| Moment {
            position: (home * (at - now.at)).as_vec3(),
            facing,
            velocity: home.as_quat() * velocity,
        };
        let moment = |&offset: &f32| {
            if offset <= 0.0 {
                let ago = f64::from(-offset);
                let then = self.before(ago)?;
                let facing = (home * then.rotation).as_quat() * Vec3::Z;
                return Some(seen(then.at, facing, self.velocity(ago)));
            }
            let step = f64::from(offset) / STEP;
            let of = |step: usize| ahead.get(step).or(ahead.last()).copied();
            let (a, b) = (of(step as usize)?, of(step as usize + 1)?);
            let part = step.fract();
            let turned = a.turned + (b.turned - a.turned) * part as f32;
            // Turned about its up, seen from the character.
            let up = self.heading.as_ref().map_or(Vec3::Y, |heading| heading.up);
            let up = home.as_quat() * up;
            let facing = Quat::from_axis_angle(up, turned) * Vec3::Z;
            let velocity = a.velocity.lerp(b.velocity, part as f32);
            Some(seen(a.at.lerp(b.at, part), facing, velocity))
        };
        offsets.iter().map(moment).collect()
    }

    /// Walk on for `seconds`, a step at a time, the first of them now.
    fn foresee(&self, now: Stand, seconds: f32) -> Vec<Ahead> {
        let step = STEP as f32;
        let mut here = Ahead {
            at: now.at,
            velocity: self.velocity(0.0),
            turned: 0.0,
        };
        let mut ahead = vec![here];
        let mut next = 0;
        for _ in 0..(seconds.min(FURTHEST) / step).ceil() as usize {
            if let Some(heading) = &self.heading {
                let wanted = heading.wanted(here, &mut next);
                let most = heading.acceleration.max(0.1) * step;
                here.velocity += (wanted - here.velocity).clamp_length_max(most);
                let up = heading.up;
                let flat = |v: Vec3| v.reject_from_normalized(up);
                let faces = flat(heading.faces.unwrap_or(here.velocity));
                if faces.length() > CREEP {
                    let front = Quat::from_axis_angle(up, here.turned) * flat(heading.front);
                    let left = front.cross(faces).dot(up).atan2(front.dot(faces));
                    here.turned += left.clamp(-TURN * step, TURN * step);
                }
            }
            here.at += here.velocity.as_dvec3() * STEP;
            ahead.push(here);
        }
        ahead
    }
}

/// A step of what is foreseen, in the world.
#[derive(Clone, Copy)]
struct Ahead {
    at: DVec3,
    velocity: Vec3,
    /// How far it has turned from how it stands now, radians.
    turned: f32,
}

impl Heading {
    /// The velocity to have at a place, on the way to point number `next`.
    fn wanted(&self, here: Ahead, next: &mut usize) -> Vec3 {
        let speed = self.speed.max(0.0);
        // Corners are cut as widely as there is speed to turn.
        let near = f64::from((here.velocity.length() * 0.15).max(0.05));
        while *next + 1 < self.way.len() && self.way[*next].distance(here.at) < near {
            *next += 1;
        }
        let Some(&to) = self.way.get(*next) else {
            return Vec3::ZERO;
        };
        let mut left = to.distance(here.at);
        let way = ((to - here.at) / left.max(1e-6)).as_vec3();
        for pair in self.way[*next..].windows(2) {
            left += pair[0].distance(pair[1]);
        }
        // No faster than it can still stop, and not past the end in a step.
        let stops = (2.0 * self.acceleration.max(0.1) * left as f32).sqrt();
        way * speed.min(stops).min(left as f32 / STEP as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stand(x: f64, z: f64, yaw: f64) -> Stand {
        Stand {
            at: DVec3::new(x, 0.0, z),
            rotation: DQuat::from_rotation_y(yaw),
        }
    }

    /// Two seconds along +x at 2 m/s, facing that way.
    fn walked() -> Track {
        let mut track = Track::default();
        for frame in 0..=120 {
            let x = f64::from(frame) / 30.0;
            track.note(stand(x, 5.0, std::f64::consts::FRAC_PI_2), 1.0 / 60.0);
        }
        track
    }

    fn near(a: Vec3, b: Vec3, most: f32) {
        assert!(a.distance(b) <= most, "{a} is not {b}");
    }

    #[test]
    fn the_past_is_where_it_was_and_the_future_goes_on() {
        let track = walked();
        let moments = track.moments(&[-1.0, -0.33, 0.5, 1.0]).unwrap();
        for (moment, seconds) in moments.iter().zip([-1.0, -0.33, 0.5, 1.0]) {
            near(moment.position, Vec3::Z * 2.0 * seconds, 0.02);
            near(moment.velocity, Vec3::Z * 2.0, 0.02);
            near(moment.facing, Vec3::Z, 0.01);
        }
        assert!((track.speed() - 2.0).abs() < 0.02);
        assert!(Track::default().moments(&[0.5]).is_none());
    }

    #[test]
    fn it_goes_around_the_corner_and_stops_at_the_end() {
        let mut track = walked();
        // One metre on, then two to its left, which is -z.
        track.heading = Some(Heading {
            way: vec![DVec3::new(5.0, 0.0, 5.0), DVec3::new(5.0, 0.0, 3.0)],
            speed: 2.0,
            acceleration: 20.0,
            front: Vec3::X,
            faces: None,
            up: Vec3::Y,
        });
        let [a, b, c] = track.moments(&[0.4, 1.0, 2.5]).unwrap()[..] else {
            panic!("three moments");
        };
        near(a.position, Vec3::Z * 0.8, 0.1);
        near(b.position, Vec3::new(1.0, 0.0, 1.0), 0.25);
        near(b.facing, Vec3::X, 0.1);
        near(c.position, Vec3::new(2.0, 0.0, 1.0), 0.1);
        near(c.velocity, Vec3::ZERO, 0.05);
        // Looking elsewhere it goes the same way.
        track.heading.as_mut().unwrap().faces = Some(Vec3::X);
        let [d] = track.moments(&[1.0]).unwrap()[..] else {
            panic!("one moment");
        };
        near(d.position, b.position, 1e-4);
        near(d.facing, Vec3::Z, 0.01);
    }

    /// On the side of a planet it is the same, seen from the character.
    #[test]
    fn around_a_corner_on_a_planets_side() {
        let side = DQuat::from_rotation_z(-std::f64::consts::FRAC_PI_2);
        let seen = |turn: DQuat| {
            let mut track = Track::default();
            for frame in 0..=120 {
                let level = stand(f64::from(frame) / 30.0, 5.0, std::f64::consts::FRAC_PI_2);
                let turned = Stand {
                    at: turn * level.at,
                    rotation: turn * level.rotation,
                };
                track.note(turned, 1.0 / 60.0);
            }
            track.heading = Some(Heading {
                way: [DVec3::new(5.0, 0.0, 5.0), DVec3::new(5.0, 0.0, 3.0)]
                    .map(|p| turn * p)
                    .to_vec(),
                speed: 2.0,
                acceleration: 20.0,
                front: turn.as_quat() * Vec3::X,
                faces: None,
                up: turn.as_quat() * Vec3::Y,
            });
            track.moments(&[-0.5, 0.4, 1.0]).unwrap()
        };
        for (level, turned) in seen(DQuat::IDENTITY).iter().zip(seen(side)) {
            near(turned.position, level.position, 1e-3);
            near(turned.facing, level.facing, 1e-3);
            near(turned.velocity, level.velocity, 1e-3);
        }
    }

    #[test]
    fn it_starts_and_stops_no_faster_than_it_can() {
        let mut track = walked();
        track.heading = Some(Heading {
            acceleration: 4.0,
            ..Heading::default()
        });
        let [half, stopped] = track.moments(&[0.25, 1.0]).unwrap()[..] else {
            panic!("two moments");
        };
        near(half.velocity, Vec3::Z, 0.15);
        near(stopped.velocity, Vec3::ZERO, 1e-3);
        near(stopped.position, Vec3::Z * 0.5, 0.06);
    }

    #[test]
    fn whoever_is_put_elsewhere_has_no_past_there() {
        let mut track = walked();
        track.note(stand(500.0, 5.0, 0.0), 1.0 / 60.0);
        let [before, after] = track.moments(&[-0.5, 0.5]).unwrap()[..] else {
            panic!("two moments");
        };
        near(before.position, Vec3::ZERO, 1e-6);
        near(after.position, Vec3::ZERO, 1e-6);
    }

    /// Speeds seen while walking along +x at 2 m/s for two seconds, moved
    /// every `every` frames of `frame` seconds, and then while standing for one.
    fn paces(frame: f32, every: usize) -> (Vec<f32>, Vec<f32>, Pace) {
        let mut pace = Pace::default();
        let frames = |seconds: f32| (seconds / frame).round() as usize;
        let place = |i: usize| 2.0 * f64::from(frame) * (i - i % every) as f64;
        pace.note(DVec3::ZERO, frame);
        // It stood for a while before.
        (0..frames(1.0)).for_each(|_| pace.note(DVec3::ZERO, frame));
        let mut see = |at: f64| {
            pace.note(DVec3::X * at, frame);
            pace.speed()
        };
        let walks = (1..=frames(2.0)).map(|i| see(place(i))).collect();
        let last = place(frames(2.0));
        let stands = (0..frames(1.0)).map(|_| see(last)).collect();
        (walks, stands, pace)
    }

    #[test]
    fn a_pace_is_the_same_moved_every_frame_or_some_frames_apart() {
        for (frame, every) in [
            (1.0 / 60.0, 1),
            (1.0 / 60.0, 15),
            (1.0 / 144.0, 3),
            (0.1, 1),
        ] {
            let (walks, stands, pace) = paces(frame, every);
            let steady = &walks[walks.len() / 2..];
            assert!(
                steady.iter().all(|speed| (speed - 2.0).abs() < 0.1),
                "moved every {every} of {frame}: {steady:?}"
            );
            // Never faster than it goes, from the first step on.
            assert!(walks.iter().all(|speed| *speed < 2.1), "{walks:?}");
            assert_eq!(stands.last(), Some(&0.0));
            assert_eq!(pace.direction(DQuat::IDENTITY), None);
        }
    }

    #[test]
    fn which_way_it_goes_is_told_from_the_way_it_faces() {
        let mut pace = Pace::default();
        for frame in 0..60 {
            pace.note(DVec3::X * f64::from(frame) * 0.03, 1.0 / 60.0);
        }
        // It faces along +z turned by the angle: ahead, to its left, right, back.
        let seen = |degrees: f64| pace.direction(DQuat::from_rotation_y(degrees.to_radians()));
        for (facing, told) in [(90.0, 0.0), (0.0, -90.0), (180.0, 90.0), (120.0, 30.0)] {
            let seen = seen(facing).unwrap();
            assert!((seen - told).abs() < 0.1, "facing {facing}: {seen}");
        }
    }

    #[test]
    fn falling_and_being_put_elsewhere_are_no_pace() {
        let mut pace = Pace::default();
        for frame in 0..60 {
            pace.note(DVec3::NEG_Y * f64::from(frame), 1.0 / 60.0);
        }
        assert_eq!(pace.speed(), 0.0);
        pace.note(DVec3::X * 50.0, 1.0 / 60.0);
        pace.note(DVec3::X * 50.0, 1.0 / 60.0);
        assert_eq!(pace.speed(), 0.0);
    }
}
