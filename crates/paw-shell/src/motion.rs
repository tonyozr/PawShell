//! Springs for the shell's small animations.
//!
//! Each value is a damped spring pulled towards its target: a new target
//! keeps the value's current speed, so a hover that ends half-way, or a
//! press during a bounce, turns around smoothly instead of jumping. The
//! window asks for frames only while some spring still moves.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::Instant;

/// How a spring moves: `response` is roughly the time (s) to get there,
/// `damping` 1.0 arrives without overshoot, lower values bounce.
#[derive(Clone, Copy, Debug)]
pub struct Feel {
    pub response: f32,
    pub damping: f32,
}

impl Feel {
    pub const fn new(response: f32, damping: f32) -> Self {
        Feel { response, damping }
    }
}

#[derive(Clone, Copy, Debug)]
struct Spring {
    value: f32,
    velocity: f32,
    target: f32,
    feel: Feel,
}

impl Spring {
    fn step(&mut self, dt: f32) {
        let omega = std::f32::consts::TAU / self.feel.response.max(0.01);
        let stiffness = omega * omega;
        let damping = 2. * self.feel.damping * omega;
        // Small fixed steps: stable for any frame time.
        let mut left = dt;
        while left > 0. {
            let h = left.min(1. / 240.);
            let force = stiffness * (self.target - self.value) - damping * self.velocity;
            self.velocity += force * h;
            self.value += self.velocity * h;
            left -= h;
        }
        if self.settled() {
            self.value = self.target;
            self.velocity = 0.;
        }
    }

    fn settled(&self) -> bool {
        (self.target - self.value).abs() < 1e-3 && self.velocity.abs() < 1e-2
    }
}

/// Springs by key; a key not seen yet rests at `rest`.
pub struct Springs<K> {
    springs: HashMap<K, Spring>,
    rest: f32,
    /// When the springs last moved (none: all were still).
    last: Option<Instant>,
}

impl<K: Eq + Hash + Clone> Springs<K> {
    pub fn new(rest: f32) -> Self {
        Springs {
            springs: HashMap::new(),
            rest,
            last: None,
        }
    }

    pub fn get(&self, key: &K) -> f32 {
        self.springs.get(key).map_or(self.rest, |s| s.value)
    }

    /// Pulls `key` towards `to`, from wherever it is now.
    pub fn go(&mut self, key: K, to: f32, feel: Feel) {
        let rest = self.rest;
        let spring = self.springs.entry(key).or_insert(Spring {
            value: rest,
            velocity: 0.,
            target: rest,
            feel,
        });
        spring.target = to;
        spring.feel = feel;
    }

    /// Puts `key` at `value`, still.
    pub fn set(&mut self, key: K, value: f32) {
        self.springs.insert(
            key,
            Spring {
                value,
                velocity: 0.,
                target: value,
                feel: Feel::new(0.3, 1.),
            },
        );
    }

    pub fn remove(&mut self, key: &K) {
        self.springs.remove(key);
    }

    /// Advances every spring to `now`; whether any still moves.
    pub fn step(&mut self, now: Instant) -> bool {
        // A long pause (nothing moved) must not become one huge step.
        let dt = self
            .last
            .map_or(0., |last| now.saturating_duration_since(last).as_secs_f32())
            .min(1. / 20.);
        let mut moving = false;
        for spring in self.springs.values_mut() {
            if !spring.settled() {
                spring.step(dt);
                moving |= !spring.settled();
            }
        }
        // All still: the next start steps from then, not from now.
        self.last = moving.then_some(now);
        moving
    }
}
