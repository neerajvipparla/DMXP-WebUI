//! Comparing readings: rates, history and events. Nothing here touches DMXP.
//!
//! The numbers come from shared memory, so any of them may be garbage.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Instant;

use super::text::isolated;
use crate::api::{Channel, Event, EventKind, Life, Program, Reading, HISTORY};

/// Intervals that `net_rate` and `grew_by` look back over.
const NET: usize = 8;
/// Intervals without traffic that make a channel quiet.
const QUIET: usize = 4;
const EVENTS: usize = 50;

#[derive(Clone, Debug, Default)]
pub(super) struct RawChannel {
    pub id: u32,
    /// As it is to be shown.
    pub name: Option<String>,
    pub capacity: u64,
    pub in_old_ring: u64,
    pub head: u64,
    pub tail: u64,
    pub lost: u64,
    pub repaired: u64,
    pub corrupt: u64,
}

#[derive(Clone, Debug)]
pub(super) struct RawProgram {
    /// DMXP's number for this program's entry. New each time a program opens the region.
    pub owner: u64,
    pub program: Program,
}

pub(super) struct Snapshot {
    pub at: Instant,
    pub at_ms: u64,
    pub region_id: u64,
    pub channels: Vec<RawChannel>,
    /// Channels that exist but couldn't be read.
    pub damaged: Vec<u32>,
    pub programs: Vec<RawProgram>,
}

#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    head: u64,
    tail: u64,
}

#[derive(Default)]
struct Track {
    samples: VecDeque<Sample>,
    readings: VecDeque<Reading>,
    last: RawChannel,
    /// We have said that it is full, and it has had no room since.
    full: bool,
}

impl Track {
    /// Whether `now` can't be a later look at the same channel.
    fn is_another(&self, now: &RawChannel) -> bool {
        let was = &self.last;
        now.name != was.name
            || now.head < was.head
            || now.tail < was.tail
            || now.capacity < was.capacity
            || now.lost < was.lost
            || now.repaired < was.repaired
    }
}

#[derive(Default)]
pub(super) struct Tracker {
    /// `None` until the first reading.
    region_id: Option<u64>,
    channels: BTreeMap<u32, Track>,
    programs: BTreeMap<u64, Program>,
    /// Programs that we have said crashed.
    crashed: BTreeSet<u64>,
    events: VecDeque<Event>,
}

impl RawChannel {
    /// What events call it.
    fn label(&self) -> String {
        match &self.name {
            Some(name) => isolated(name),
            None => format!("channel {}", self.id),
        }
    }
}

fn count(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", grouped(n), if n == 1 { one } else { many })
}

/// 65536 as "65,536", like the page writes numbers.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

impl Tracker {
    pub(super) fn channel_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.channels.keys().copied()
    }

    /// Newest first.
    pub(super) fn events(&self) -> Vec<Event> {
        self.events.iter().cloned().collect()
    }

    /// Oldest first.
    pub(super) fn history(&self) -> BTreeMap<u32, Vec<Reading>> {
        self.channels
            .iter()
            .map(|(&id, track)| (id, track.readings.iter().copied().collect()))
            .collect()
    }

    fn tell(&mut self, at_ms: u64, kind: EventKind, channel: Option<u32>, text: String) {
        self.events.push_front(Event {
            at_ms,
            kind,
            text,
            channel,
        });
        self.events.truncate(EVENTS);
    }

    /// A new channel has this number. Events about an older one must not lead to it.
    fn forget_number(&mut self, id: u32) {
        for event in &mut self.events {
            if event.channel == Some(id) {
                event.channel = None;
            }
        }
    }

    /// Take in a reading and return the channels as they are to be shown. `running` says
    /// whether there is a process with a pid.
    pub(super) fn take(&mut self, now: Snapshot, running: &dyn Fn(u32) -> bool) -> Vec<Channel> {
        if self.region_id.is_some_and(|id| id != now.region_id) {
            *self = Self::default();
        }
        let first = self.region_id.replace(now.region_id).is_none();
        let at_ms = now.at_ms;

        let mut before = std::mem::take(&mut self.channels);
        // Channels on which the repair counters rose: something died while using them.
        let mut repaired_on = BTreeSet::new();
        let mut channels = Vec::with_capacity(now.channels.len());
        for raw in &now.channels {
            let id = raw.id;
            let name = raw.label();
            let broken = raw.head > raw.tail;
            let mut track = before.remove(&id);
            let was_broken = track.as_ref().is_some_and(|t| t.last.head > t.last.tail);
            if broken || was_broken {
                track = None;
            } else if let Some(old) = track.take_if(|t| t.is_another(raw)) {
                self.forget_number(id);
                let text = if old.last.name == raw.name {
                    format!("{name} was removed and created again")
                } else {
                    let text = format!("{} was removed", old.last.label());
                    self.tell(at_ms, EventKind::Removed, None, text);
                    format!("{name} was created")
                };
                self.tell(at_ms, EventKind::Created, Some(id), text);
            } else if track.is_none() && !first {
                self.forget_number(id);
                let text = format!("{name} was created");
                self.tell(at_ms, EventKind::Created, Some(id), text);
            }

            let mut track = match track {
                Some(track) => {
                    if raw.capacity > track.last.capacity {
                        let text = format!("{name} grew to {} slots", grouped(raw.capacity));
                        self.tell(at_ms, EventKind::Grown, Some(id), text);
                    }
                    let lost = raw.lost.saturating_sub(track.last.lost);
                    if lost > 0 {
                        let what = count(lost, "message was", "messages were");
                        let text = format!("{name}: {what} taken and never delivered");
                        self.tell(at_ms, EventKind::Lost, Some(id), text);
                    }
                    let repaired = raw.repaired.saturating_sub(track.last.repaired);
                    if repaired > 0 {
                        let what = count(repaired, "slot", "slots");
                        let text = format!("{name}: {what} left by a dead program repaired");
                        self.tell(at_ms, EventKind::Repaired, Some(id), text);
                    }
                    if lost > 0 || repaired > 0 {
                        repaired_on.insert(id);
                    }
                    track
                }
                None => Track::default(),
            };

            let waiting = raw.tail.saturating_sub(raw.head);
            let full = !broken && waiting.saturating_sub(raw.in_old_ring) >= raw.capacity;
            if full && !track.full && !first {
                let text = format!("{name} is full. Senders have to wait.");
                self.tell(at_ms, EventKind::Full, Some(id), text);
            }
            track.full = full;
            track.last = raw.clone();

            track.samples.push_back(Sample {
                at: now.at,
                head: raw.head,
                tail: raw.tail,
            });
            let length = track.samples.len().min(HISTORY);
            track.samples.drain(..track.samples.len() - length);
            // The reading `intervals` ago, or the oldest, and the seconds since.
            let back = |intervals: usize| {
                let sample = track.samples[length.saturating_sub(intervals + 1)];
                let seconds = now.at.saturating_duration_since(sample.at).as_secs_f64();
                (sample, seconds)
            };
            let per_second = |n: f64, seconds: f64| (seconds > 0.0).then_some(n / seconds);

            let (previous, seconds) = back(1);
            let sent_rate = per_second(raw.tail.saturating_sub(previous.tail) as f64, seconds);
            let received_rate = per_second(raw.head.saturating_sub(previous.head) as f64, seconds);
            let (old, seconds) = back(NET);
            let grew_by = i128::from(waiting) - i128::from(old.tail.saturating_sub(old.head));
            let grew_by = grew_by.clamp(i64::MIN.into(), i64::MAX.into()) as i64;
            let net_rate = per_second(grew_by as f64, seconds).unwrap_or(0.0);
            let (old, _) = back(QUIET);
            // One reading says nothing about traffic.
            let quiet = length > 1 && old.head == raw.head && old.tail == raw.tail;

            track
                .readings
                .push_back((at_ms, waiting, sent_rate, received_rate));
            while track.readings.len() > HISTORY {
                track.readings.pop_front();
            }
            self.channels.insert(id, track);

            channels.push(Channel {
                id,
                name: raw.name.clone(),
                capacity: raw.capacity,
                in_old_ring: raw.in_old_ring,
                head: raw.head,
                tail: raw.tail,
                sent_rate,
                received_rate,
                net_rate,
                grew_by,
                quiet,
                lost: raw.lost,
                repaired: raw.repaired,
                corrupt: raw.corrupt,
            });
        }
        for (id, track) in before {
            if now.damaged.contains(&id) {
                self.channels.insert(id, track);
            } else if !first {
                let text = format!("{} was removed", track.last.label());
                self.tell(at_ms, EventKind::Removed, Some(id), text);
            }
        }

        self.take_programs(now.programs, at_ms, first, &repaired_on, running);
        channels
    }

    fn take_programs(
        &mut self,
        programs: Vec<RawProgram>,
        at_ms: u64,
        first: bool,
        repaired_on: &BTreeSet<u32>,
        running: &dyn Fn(u32) -> bool,
    ) {
        let current: BTreeMap<u64, Program> = programs
            .into_iter()
            .map(|raw| (raw.owner, raw.program))
            .collect();
        let before = std::mem::replace(&mut self.programs, current.clone());
        let gone: Vec<(&u64, &Program)> = before
            .iter()
            .filter(|(owner, _)| !current.contains_key(owner))
            .collect();

        // What to add when the last receiver of a channel has gone. Said once per channel.
        let mut told = BTreeSet::new();
        let mut deserted = |program: &Program| {
            let channels: Vec<String> = program
                .receives
                .iter()
                .filter(|&&id| self.channels.contains_key(&id))
                .filter(|id| {
                    !current
                        .values()
                        .any(|other| other.state != Life::Dead && other.receives.contains(id))
                })
                .filter(|&&id| told.insert(id))
                .map(|id| self.channels[id].last.label())
                .collect();
            if channels.is_empty() {
                String::new()
            } else {
                format!(". Nothing receives from {} now.", channels.join(", "))
            }
        };
        let say = |program: &Program, what: &str| match &program.name {
            Some(name) => format!("{} {what} (pid {})", isolated(name), program.pid),
            None => format!("pid {} {what}", program.pid),
        };
        let uses = |program: &Program, id: &u32| {
            program.sends.contains(id) || program.receives.contains(id)
        };

        // A program that died and was cleaned up between two readings looks like one that
        // left. It did die if repairs were needed on a channel that no other program we know
        // to have gone could explain.
        let vanished: Vec<(&u64, &Program)> = gone
            .iter()
            .filter(|(_, program)| program.state != Life::Dead && !running(program.pid))
            .copied()
            .collect();
        let proven: BTreeSet<u64> = repaired_on
            .iter()
            .filter(|id| {
                !before
                    .values()
                    .chain(current.values())
                    .any(|p| p.state == Life::Dead && uses(p, id))
            })
            .filter_map(|id| {
                let mut users = vanished.iter().filter(|(_, p)| uses(p, id));
                let (&owner, _) = users.next()?;
                users.next().is_none().then_some(owner)
            })
            .collect();

        let mut news = Vec::new();
        if !first {
            for (&owner, program) in &current {
                let was = before.get(&owner);
                if program.state == Life::Dead {
                    if was.is_none_or(|was| was.state != Life::Dead) {
                        news.push((EventKind::Crashed, say(program, "crashed"), Some(program)));
                        self.crashed.insert(owner);
                    }
                } else if was.is_none() {
                    news.push((EventKind::Joined, say(program, "joined"), None));
                }
            }
            for &(&owner, program) in &gone {
                if self.crashed.contains(&owner) {
                    continue;
                }
                let (kind, what) = if program.state == Life::Dead || proven.contains(&owner) {
                    (EventKind::Crashed, "crashed")
                } else if running(program.pid) {
                    (EventKind::Left, "left")
                } else {
                    // It may have exited properly or been killed.
                    (EventKind::Left, "stopped")
                };
                news.push((kind, say(program, what), Some(program)));
            }
        }
        // The newest event is shown first, so that is the one to say it.
        for (_, text, gone) in news.iter_mut().rev() {
            if let Some(program) = gone {
                text.push_str(&deserted(program));
            }
        }
        self.crashed.retain(|owner| current.contains_key(owner));
        for (kind, text, _) in news {
            self.tell(at_ms, kind, None, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Feeds a tracker readings that are a second apart.
    struct Feed {
        tracker: Tracker,
        start: Instant,
        second: u64,
        running: Vec<u32>,
    }

    impl Feed {
        fn new() -> Self {
            Self {
                tracker: Tracker::default(),
                start: Instant::now(),
                second: 0,
                running: Vec::new(),
            }
        }

        fn take(&mut self, channels: &[RawChannel], programs: &[RawProgram]) -> Vec<Channel> {
            self.second += 1;
            let snapshot = Snapshot {
                at: self.start + Duration::from_secs(self.second),
                at_ms: self.second * 1000,
                region_id: 1,
                channels: channels.to_vec(),
                damaged: Vec::new(),
                programs: programs.to_vec(),
            };
            let running = self.running.clone();
            self.tracker.take(snapshot, &|pid| running.contains(&pid))
        }

        fn texts(&self) -> Vec<String> {
            self.tracker
                .events()
                .into_iter()
                .map(|e| e.text)
                .rev()
                .collect()
        }
    }

    fn channel(id: u32, head: u64, tail: u64) -> RawChannel {
        RawChannel {
            id,
            name: (id == 1).then(|| "jobs".to_owned()),
            capacity: 8,
            head,
            tail,
            ..RawChannel::default()
        }
    }

    fn program(pid: u32, state: Life, receives: &[u32]) -> RawProgram {
        RawProgram {
            owner: u64::from(pid),
            program: Program {
                pid,
                name: Some(format!("p{pid}")),
                state,
                started_ms: 0,
                sends: Vec::new(),
                receives: receives.to_vec(),
            },
        }
    }

    #[test]
    fn numbers_are_grouped() {
        let texts = [0, 999, 1000, 65_536, 1_048_576].map(grouped);
        assert_eq!(texts, ["0", "999", "1,000", "65,536", "1,048,576"]);
    }

    #[test]
    fn rates_look_back_the_right_distance() {
        let mut feed = Feed::new();
        let first = &feed.take(&[channel(1, 0, 0)], &[])[0];
        assert_eq!(
            (first.sent_rate, first.net_rate, first.quiet),
            (None, 0.0, false)
        );
        // Three sent and one received each second.
        let mut last = Vec::new();
        for n in 1..=10 {
            last = feed.take(&[channel(1, n, 3 * n)], &[]);
        }
        let got = &last[0];
        assert_eq!((got.sent_rate, got.received_rate), (Some(3.0), Some(1.0)));
        assert_eq!((got.net_rate, got.grew_by, got.quiet), (2.0, 16, false));
        for still in 1..=4 {
            last = feed.take(&[channel(1, 10, 30)], &[]);
            assert_eq!(last[0].quiet, still == 4);
        }
    }

    #[test]
    fn history_is_limited_and_goes_with_its_channel() {
        let mut feed = Feed::new();
        for n in 0..(HISTORY as u64 + 20) {
            feed.take(&[channel(1, 0, n)], &[]);
        }
        let history = &feed.tracker.history()[&1];
        assert_eq!(history.len(), HISTORY);
        assert_eq!(history[0].1, 20);
        feed.take(&[], &[]);
        assert!(feed.tracker.history().is_empty());
        assert_eq!(feed.texts().last().unwrap(), "jobs was removed");
    }

    #[test]
    fn garbage_gives_no_nonsense_and_no_panic() {
        let mut feed = Feed::new();
        feed.take(&[channel(1, 0, 5), channel(20, 9, 9)], &[]);
        // The head passed the tail.
        let got = feed.take(&[channel(1, u64::MAX, 3), channel(20, 9, 9)], &[]);
        assert_eq!((got[0].sent_rate, got[0].grew_by), (None, 0));
        let mut wild = channel(1, 0, u64::MAX);
        wild.capacity = 0;
        wild.lost = u64::MAX;
        let got = feed.take(&[wild, channel(20, 9, 9)], &[]);
        assert!(got[0].net_rate.is_finite());
        assert!(got[0].grew_by >= 0);
        let got = feed.take(&[channel(1, u64::MAX, u64::MAX), channel(20, 9, 9)], &[]);
        assert!(got[0].net_rate.is_finite());
        let got = feed.take(&[channel(1, 0, 1), channel(20, 9, 9)], &[]);
        // Going backwards means a new channel.
        assert_eq!(got[0].sent_rate, None);
        assert_eq!(feed.tracker.history()[&1].len(), 1);
    }

    #[test]
    fn a_full_channel_is_reported_once_until_it_has_room() {
        let mut feed = Feed::new();
        feed.take(&[channel(1, 0, 0)], &[]);
        for head in [0, 0, 1, 1] {
            feed.take(&[channel(1, head, 8 + head)], &[]);
        }
        let full = "jobs is full. Senders have to wait.";
        assert_eq!(feed.texts(), [full]);
        feed.take(&[channel(1, 5, 9)], &[]);
        feed.take(&[channel(1, 5, 13)], &[]);
        assert_eq!(feed.texts(), [full, full]);
    }

    #[test]
    fn a_grown_channel_with_old_messages_is_not_called_full() {
        let mut feed = Feed::new();
        feed.take(&[channel(1, 0, 8)], &[]);
        let grown = |head, tail| RawChannel {
            capacity: 16,
            in_old_ring: 8 - head,
            ..channel(1, head, tail)
        };
        feed.take(&[grown(0, 8)], &[]);
        // 16 wait, but 8 of them are in the old ring.
        feed.take(&[grown(0, 16)], &[]);
        // More wait than it has slots, and it still has one free.
        let got = feed.take(&[grown(3, 23)], &[]);
        assert_eq!((got[0].tail - got[0].head, got[0].in_old_ring), (20, 5));
        assert_eq!(feed.texts(), ["jobs grew to 16 slots"]);
        feed.take(&[grown(3, 24)], &[]);
        assert_eq!(feed.texts().len(), 2);
    }

    #[test]
    fn nothing_is_news_at_the_first_reading() {
        let mut feed = Feed::new();
        let mut full = channel(1, 0, 8);
        full.lost = 2;
        let dead = program(4, Life::Dead, &[1]);
        feed.take(&[full.clone()], std::slice::from_ref(&dead));
        feed.take(&[full.clone()], &[dead]);
        assert!(feed.texts().is_empty());
        // It was dead when it went.
        feed.take(&[full], &[]);
        assert_eq!(
            feed.texts(),
            ["p4 crashed (pid 4). Nothing receives from jobs now."]
        );
    }

    #[test]
    fn programs_that_come_and_go() {
        let mut feed = Feed::new();
        let jobs = [channel(1, 0, 0)];
        feed.take(&jobs, &[]);
        let (a, b) = (program(1, Life::Alive, &[1]), program(2, Life::Alive, &[1]));
        feed.take(&jobs, &[a.clone(), b.clone()]);
        // `a` closed the region and runs on; then `b` ends, one way or another.
        feed.running = vec![1];
        feed.take(&jobs, &[b]);
        feed.take(&jobs, &[]);
        assert_eq!(
            feed.texts(),
            [
                "p1 joined (pid 1)",
                "p2 joined (pid 2)",
                "p1 left (pid 1)",
                "p2 stopped (pid 2). Nothing receives from jobs now.",
            ]
        );
        // Seen dead: said once, and nothing more when it is cleaned up.
        feed.take(&jobs, &[a]);
        feed.take(&jobs, &[program(1, Life::Dead, &[])]);
        feed.take(&jobs, &[program(1, Life::Dead, &[])]);
        feed.take(&jobs, &[]);
        assert_eq!(feed.texts()[5..], ["p1 crashed (pid 1)"]);
    }

    #[test]
    fn receivers_that_go_together_leave_a_channel_once() {
        let mut feed = Feed::new();
        let jobs = [channel(1, 0, 0)];
        let workers = [1, 2, 3].map(|n| program(n, Life::Alive, &[1]));
        feed.take(&jobs, &workers);
        feed.take(&jobs, &[]);
        let texts = feed.texts();
        assert_eq!(texts.len(), 3);
        // The last one is the newest, which the page shows first.
        for (i, text) in texts.iter().enumerate() {
            assert_eq!(
                text.contains("Nothing receives from jobs"),
                i == 2,
                "{text}"
            );
        }
    }

    #[test]
    fn a_vanished_program_crashed_only_if_repairs_prove_it() {
        let repaired = |n| RawChannel {
            repaired: n,
            lost: n,
            ..channel(1, 1, 1)
        };
        let mut feed = Feed::new();
        feed.take(&[repaired(0)], &[program(1, Life::Alive, &[1])]);
        feed.take(&[repaired(1)], &[]);
        assert_eq!(
            feed.texts(),
            [
                "jobs: 1 message was taken and never delivered",
                "jobs: 1 slot left by a dead program repaired",
                "p1 crashed (pid 1). Nothing receives from jobs now.",
            ]
        );
        // With two that could explain it, neither is accused.
        let two = [program(2, Life::Alive, &[1]), program(3, Life::Alive, &[1])];
        feed.take(&[repaired(1)], &two);
        feed.take(&[repaired(2)], &[]);
        assert!(
            feed.texts()[3..]
                .iter()
                .filter(|t| t.contains("crashed"))
                .count()
                == 0
        );
    }

    #[test]
    fn a_number_can_pass_to_another_channel() {
        let named = |name: &str, tail| RawChannel {
            name: Some(name.to_owned()),
            ..channel(255, 0, tail)
        };
        let mut feed = Feed::new();
        feed.take(&[named("jobs", 0)], &[]);
        feed.take(&[named("jobs", 8)], &[]);
        // No number went down.
        let mail = RawChannel {
            capacity: 16,
            ..named("mail", 8)
        };
        let got = feed.take(&[mail], &[]);
        assert_eq!(
            (got[0].sent_rate, got[0].name.as_deref()),
            (None, Some("mail"))
        );
        assert_eq!(feed.tracker.history()[&255].len(), 1);
        assert_eq!(
            feed.texts(),
            [
                "jobs is full. Senders have to wait.",
                "jobs was removed",
                "mail was created",
            ]
        );
        // Only the newest is about the channel that has the number now.
        let channels: Vec<_> = feed.tracker.events().iter().map(|e| e.channel).collect();
        assert_eq!(channels, [Some(255), None, None]);
    }

    #[test]
    fn a_name_cannot_turn_the_rest_of_an_event_around() {
        let mut feed = Feed::new();
        feed.take(&[], &[]);
        let name = Some("\u{202e}\u{2069}gpj".to_owned());
        feed.take(
            &[RawChannel {
                name,
                ..channel(2, 0, 0)
            }],
            &[],
        );
        assert_eq!(feed.texts(), ["\u{2068}gpj\u{2069} was created"]);
    }

    #[test]
    fn events_are_limited() {
        let mut feed = Feed::new();
        for n in 0..100 {
            feed.take(&[channel(1, 0, 0)], &[program(n, Life::Alive, &[])]);
        }
        assert_eq!(feed.tracker.events().len(), EVENTS);
        assert!(feed.tracker.events()[0].at_ms > feed.tracker.events()[49].at_ms);
    }
}
