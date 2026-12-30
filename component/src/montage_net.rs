//! Montages over the network. The server says what it plays in
//! `net_montages`, a replicated property, and the players' machines follow it.
//!
//! What is said is what was asked of the Montages (play, stop, rate, pause,
//! jump), not where they are every frame: each machine runs its own clock. The
//! positions are said again now and then, for a player who joins meanwhile.
//! A player's machine that already plays a Montage it started itself (it acts
//! before the server answers) takes the server's word for that one and does not
//! start it again.

use serde::{Deserialize, Serialize};
use skeletal_assets::runtime::montage::{MontageHandle, Phase};

use super::AnimationComponent;

/// How often the positions of playing Montages are said again, seconds.
const SAY_AGAIN: f32 = 0.5;
/// How long a stop is said, seconds.
const SAY_STOPPED: f32 = 2.0;
/// How long a Montage started on a player's machine waits for the server's word.
const WAIT_FOR_SERVER: f32 = 2.0;
/// Most Montages said or remembered at once.
const MOST: usize = 8;

/// One Montage as the server has it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Said {
    serial: u32,
    montage: String,
    position: f32,
    rate: f32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    paused: bool,
    /// Counts the jumps to another section: `position` is where to go then.
    #[serde(default, skip_serializing_if = "is_zero")]
    jumps: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    next: Vec<(String, String)>,
    /// It was stopped, with this blend-out (negative: the Montage's own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stop: Option<f32>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug)]
struct Sent {
    handle: MontageHandle,
    said: Said,
    stopped_for: f32,
}

#[derive(Debug)]
struct Followed {
    handle: MontageHandle,
    said: Said,
}

#[derive(Debug, Default)]
pub(crate) struct MontageNet {
    // The server.
    sent: Vec<Sent>,
    serial: u32,
    changed: bool,
    since_said: f32,
    // A player's machine.
    followed: Vec<Followed>,
    /// Started here and not yet heard of from the server, with their age.
    own: Vec<(MontageHandle, String, f32)>,
    heard: String,
}

impl MontageNet {
    /// Which of the server's Montages this machine follows.
    #[cfg(test)]
    pub(crate) fn followed_serials(&self) -> Vec<u32> {
        self.followed.iter().map(|f| f.said.serial).collect()
    }

    pub(crate) fn played(
        &mut self,
        handle: MontageHandle,
        montage: &str,
        position: f32,
        rate: f32,
    ) {
        self.serial += 1;
        self.sent.push(Sent {
            handle,
            said: Said {
                serial: self.serial,
                montage: montage.to_owned(),
                position,
                rate,
                paused: false,
                jumps: 0,
                next: Vec::new(),
                stop: None,
            },
            stopped_for: 0.0,
        });
        self.own.push((handle, montage.to_owned(), 0.0));
        let extra = self.sent.len().saturating_sub(MOST);
        self.sent.drain(..extra);
        let extra = self.own.len().saturating_sub(MOST);
        self.own.drain(..extra);
        self.changed = true;
    }

    pub(crate) fn change(&mut self, handle: MontageHandle, change: Change<'_>) {
        let Some(sent) = self.sent.iter_mut().find(|s| s.handle == handle) else {
            return;
        };
        match change {
            Change::Stop(blend) => sent.said.stop = Some(blend.unwrap_or(-1.0)),
            Change::Pause(paused) => sent.said.paused = paused,
            Change::Rate(rate) => sent.said.rate = rate,
            Change::Jump => sent.said.jumps += 1,
            Change::Next(section, next) => {
                sent.said.next.retain(|(from, _)| from != section);
                sent.said.next.push((section.to_owned(), next.to_owned()));
            }
        }
        self.changed = true;
    }
}

/// A copy of a component starts with nothing playing, so with nothing said.
impl Clone for MontageNet {
    fn clone(&self) -> Self {
        Self::default()
    }
}

pub(crate) enum Change<'a> {
    Stop(Option<f32>),
    Pause(bool),
    Rate(f32),
    Jump,
    Next(&'a str, &'a str),
}

impl AnimationComponent {
    /// The server's side: keep `net_montages` saying what plays.
    pub(crate) fn say_montages(&mut self, seconds: f32) {
        let net = &mut self.montage_net;
        net.own.clear();
        if net.sent.is_empty() && !net.changed {
            return;
        }
        net.since_said += seconds;
        for sent in &mut net.sent {
            if sent.said.stop.is_some() {
                sent.stopped_for += seconds;
            }
        }
        if !net.changed && net.since_said < SAY_AGAIN {
            return;
        }
        let instances = self.anim.instance.as_ref().map(|i| i.montages.instances());
        let instances = instances.unwrap_or_default();
        net.sent.retain_mut(|sent| {
            let playing = instances.iter().find(|m| m.handle == sent.handle);
            if let Some(playing) = playing {
                sent.said.position = playing.position as f32;
            }
            // A stop is said for a while, even once the instance is gone.
            match sent.said.stop {
                Some(_) => sent.stopped_for < SAY_STOPPED,
                None => playing.is_some(),
            }
        });
        (net.changed, net.since_said) = (false, 0.0);
        let said: Vec<&Said> = net.sent.iter().map(|sent| &sent.said).collect();
        let text = serde_json::to_string(&said).unwrap_or_default();
        if text != self.net_montages {
            self.net_montages = text;
        }
    }

    /// A player's machine: do with the Montages what the server says.
    pub(crate) fn follow_montages(&mut self, seconds: f32) {
        let net = &mut self.montage_net;
        net.sent.clear();
        net.changed = false;
        net.own.retain_mut(|(_, _, age)| {
            *age += seconds;
            *age < WAIT_FOR_SERVER
        });
        if self.net_montages == net.heard {
            return;
        }
        // Until the mesh is there nothing can play; it is tried again.
        if self.anim.skeleton.is_none() {
            return;
        }
        let said: Vec<Said> = match serde_json::from_str(&self.net_montages) {
            Ok(said) => said,
            Err(error) => {
                tracing::warn!(%error, "Unreadable Montages from the server");
                Vec::new()
            }
        };
        self.montage_net.heard.clone_from(&self.net_montages);
        for said in said {
            let followed = self.montage_net.followed.iter();
            let known = followed
                .map(|f| f.said.serial)
                .position(|s| s == said.serial);
            match known {
                Some(at) => self.follow_change(at, said),
                None => self.follow_new(said),
            }
        }
    }

    fn follow_new(&mut self, said: Said) {
        let own = &mut self.montage_net.own;
        let mine = own.iter().position(|(_, id, _)| *id == said.montage);
        let handle = match mine {
            Some(at) => own.remove(at).0,
            // It is over already for whoever did not have it.
            None if said.stop.is_some() => return,
            None => match self.start_montage(&said.montage, said.rate) {
                Ok(handle) => {
                    if let Some(instance) = self.anim.instance.as_mut() {
                        instance.montages.seek(handle, f64::from(said.position));
                    }
                    handle
                }
                Err(error) => {
                    tracing::warn!(montage = %said.montage, %error, "The server's Montage does not play here");
                    return;
                }
            },
        };
        let fresh = Said {
            paused: false,
            next: Vec::new(),
            stop: None,
            ..said.clone()
        };
        let followed = &mut self.montage_net.followed;
        followed.push(Followed {
            handle,
            said: fresh,
        });
        let extra = followed.len().saturating_sub(MOST);
        followed.drain(..extra);
        let at = followed.len() - 1;
        self.follow_change(at, said);
    }

    fn follow_change(&mut self, at: usize, said: Said) {
        let followed = &mut self.montage_net.followed[at];
        let handle = followed.handle;
        let before = std::mem::replace(&mut followed.said, said.clone());
        let Some(instance) = self.anim.instance.as_mut() else {
            return;
        };
        let montages = &mut instance.montages;
        if said.rate != before.rate {
            let _ = montages.set_rate(handle, said.rate);
        }
        if said.paused != before.paused {
            montages.pause(handle, said.paused);
        }
        if said.jumps != before.jumps {
            montages.seek(handle, f64::from(said.position));
        }
        for (section, next) in said.next.iter().filter(|n| !before.next.contains(n)) {
            let _ = montages.set_next_section(handle, section, next);
        }
        let ending = montages
            .get(handle)
            .is_none_or(|m| m.phase == Phase::BlendingOut);
        if let Some(blend) = said.stop.filter(|_| before.stop.is_none() && !ending) {
            montages.stop(handle, (blend >= 0.0).then_some(blend));
        }
    }
}
