//! Reads the region once per interval.
//!
//! - `track`: what changed between two readings (rates, history, events)
//! - `names`: what a program is called
//! - `text`: how a message is shown

mod names;
mod text;
mod track;

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dmxp::Core::region::{Liveness, Region, RegionName};
use dmxp::{ChannelKey, ChannelStatus, DmxpError};

use crate::api::{
    Grown, History, Life, NextMessage, Program, Reading, Refusal, Source, State, Status, Store,
};
use track::{RawChannel, RawProgram, Snapshot, Tracker};

pub struct Config {
    /// `None`: `DMXP_REGION`, or DMXP's default.
    pub region: Option<String>,
    pub interval: Duration,
    pub allow_changes: bool,
    pub allow_contents: bool,
    pub names: BTreeMap<u32, String>,
}

/// Start reading in the background. Fails only if the configuration is unusable; a region that
/// doesn't exist yet is waited for.
pub fn start(config: Config) -> io::Result<Arc<dyn Source>> {
    let name = match &config.region {
        Some(name) => RegionName::new(name)?,
        None => RegionName::from_env()?,
    };
    if config.interval.is_zero() {
        let what = "the interval must be longer than zero";
        return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
    }
    let empty = empty_state(&config, &name, Status::Waiting, "Not read yet.".into());
    let shared = Arc::new(Shared {
        published: Mutex::new(Published {
            state: Arc::new(empty),
            history: BTreeMap::new(),
        }),
        region: Mutex::new(None),
        signal: Mutex::default(),
        wake: Condvar::new(),
        config,
        name,
    });
    let for_thread = Arc::clone(&shared);
    let thread = thread::Builder::new()
        .name("webui-reader".into())
        .spawn(move || run(&for_thread))?;
    Ok(Arc::new(Reader {
        shared,
        thread: Some(thread),
    }))
}

/// The soonest that a request can bring the next reading forward, so that requests can't make
/// us read all the time.
const SOONEST: Duration = Duration::from_secs(1);

struct Shared {
    config: Config,
    name: RegionName,
    /// Only ever held to copy something in or out, never while DMXP is used.
    published: Mutex<Published>,
    /// The region the latest reading used, for requests.
    region: Mutex<Option<Arc<Region>>>,
    signal: Mutex<Signal>,
    wake: Condvar,
}

struct Published {
    state: Arc<State>,
    history: BTreeMap<u32, Vec<Reading>>,
}

#[derive(Default)]
struct Signal {
    stop: bool,
    /// Something changed: read soon.
    soon: bool,
}

/// A panic elsewhere must not stop everyone else. What these mutexes hold is replaced whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn empty_state(config: &Config, name: &RegionName, status: Status, problem: String) -> State {
    State {
        region: name.as_str().to_owned(),
        status,
        problem: Some(problem),
        read_at_ms: None,
        interval_s: config.interval.as_secs(),
        changes: config.allow_changes,
        contents: config.allow_contents,
        size: 0,
        used: 0,
        channels: Vec::new(),
        programs: Vec::new(),
        store: Store::default(),
        events: Vec::new(),
    }
}

/// What the reading thread keeps to itself.
#[derive(Default)]
struct Own {
    region: Option<Arc<Region>>,
    tracker: Tracker,
    /// By (pid, start time).
    names: HashMap<(u32, u64), String>,
}

fn run(shared: &Shared) {
    let mut own = Own::default();
    loop {
        let began = Instant::now();
        lock(&shared.signal).soon = false;
        // A bug, or memory that DMXP itself trips over, must not end the readings.
        if catch_unwind(AssertUnwindSafe(|| cycle(shared, &mut own))).is_err() {
            let_go(shared, &mut own);
            publish_failure(
                shared,
                Status::Unreachable,
                "Reading the region failed.".into(),
            );
        }
        if !sleep(shared, began) {
            let_go(shared, &mut own);
            return;
        }
    }
}

/// Wait for the next reading. False when it is time to stop.
fn sleep(shared: &Shared, began: Instant) -> bool {
    let end = Instant::now();
    let mut signal = lock(&shared.signal);
    loop {
        if signal.stop {
            return false;
        }
        let mut due = end.checked_add(shared.config.interval);
        if signal.soon {
            let soon = began + SOONEST;
            due = Some(due.map_or(soon, |due| due.min(soon)));
        }
        let now = Instant::now();
        // An interval too long for the clock means: wait to be woken.
        let wait = due.map_or(Duration::from_secs(3600), |due| {
            due.saturating_duration_since(now)
        });
        if wait.is_zero() {
            return true;
        }
        signal = shared
            .wake
            .wait_timeout(signal, wait)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

/// Drop every hold on the region. Otherwise DMXP would hand the same object back to us.
fn let_go(shared: &Shared, own: &mut Own) {
    let for_requests = lock(&shared.region).take();
    drop(for_requests);
    own.region = None;
}

/// Forget everything about a region that is gone.
fn start_afresh(shared: &Shared, own: &mut Own, status: Status, problem: String) {
    let_go(shared, own);
    own.tracker = Tracker::default();
    own.names.clear();
    let state = empty_state(&shared.config, &shared.name, status, problem);
    let mut published = lock(&shared.published);
    published.state = Arc::new(state);
    published.history.clear();
}

/// Keep the last good numbers and say why they are old.
fn publish_failure(shared: &Shared, status: Status, problem: String) {
    let mut state = State::clone(&lock(&shared.published).state);
    state.status = status;
    state.problem = Some(problem);
    lock(&shared.published).state = Arc::new(state);
}

fn cycle(shared: &Shared, own: &mut Own) {
    if own
        .region
        .as_ref()
        .is_some_and(|region| region.check_usable().is_err())
    {
        start_afresh(shared, own, Status::Waiting, "The region was reset.".into());
    }
    let result = attach(shared, own).and_then(|region| read(shared, own, &region));
    let Err(err) = result else { return };
    match DmxpError::from_io(&err) {
        Some(DmxpError::RegionNotFound(_)) => {
            let problem = format!(
                "There is no region {:?} yet. It appears once a program that uses DMXP creates it.",
                shared.name.as_str()
            );
            start_afresh(shared, own, Status::Waiting, problem);
        }
        Some(DmxpError::RegionReset) => {
            start_afresh(shared, own, Status::Waiting, "The region was reset.".into());
        }
        _ => {
            // Attach again next time: the trouble may be with this handle.
            let_go(shared, own);
            publish_failure(shared, Status::Unreachable, err.to_string());
        }
    }
}

fn attach(shared: &Shared, own: &mut Own) -> io::Result<Arc<Region>> {
    if let Some(region) = &own.region {
        return Ok(Arc::clone(region));
    }
    // `dmxp::status` would look without a process entry, but doesn't tell the repaired slots, the
    // full chunks, the unread large messages or the region's ID, and growing needs a region anyway.
    // Without a size this never creates anything, not even lock files.
    let region = Region::open_named(&shared.name, None)?;
    own.region = Some(Arc::clone(&region));
    Ok(region)
}

fn read(shared: &Shared, own: &mut Own, region: &Arc<Region>) -> io::Result<()> {
    // These two take `admin.lock`.
    let list = region.list_channels()?;
    let size = region.size() as u64;
    // Fails if a channel is damaged; then nothing more can be allocated.
    let used = region.used().map_or(size, |used| (used as u64).min(size));
    // Before the counters: once a dead program is gone from here, they include its repair.
    let processes = region.processes();
    let channels: Vec<RawChannel> = list
        .iter()
        .map(|info| {
            let counters = region.channel_counters(info.id).unwrap_or_default();
            RawChannel {
                id: info.id,
                name: shown_name(shared, info),
                capacity: info.capacity as u64,
                in_old_ring: info.in_old_ring,
                head: info.head,
                tail: info.tail,
                lost: counters.lost_messages,
                repaired: counters.recovered_slots,
                corrupt: counters.corrupt_messages,
            }
        })
        .collect();
    // Channels that exist but can't be read are not removed ones.
    let damaged = own
        .tracker
        .channel_ids()
        .filter(|&id| !channels.iter().any(|channel| channel.id == id))
        .filter(|&id| region.channel_counters(id).is_some())
        .collect();

    let mut seen = HashMap::new();
    let mut programs: Vec<RawProgram> = processes
        .into_iter()
        .filter(|process| process.owner != region.owner())
        .map(|process| {
            let key = (process.pid, process.started_at_ms);
            let state = match process.liveness {
                Liveness::Alive => Life::Alive,
                Liveness::Dead => Life::Dead,
                Liveness::Unknown => Life::Unknown,
            };
            let name = own.names.remove(&key).or_else(|| {
                // A dead program's pid may belong to another one by now.
                (state == Life::Alive)
                    .then(|| names::program_name(process.pid))
                    .flatten()
            });
            if let Some(name) = &name {
                seen.insert(key, name.clone());
            }
            RawProgram {
                owner: process.owner.raw(),
                program: Program {
                    pid: process.pid,
                    name,
                    state,
                    started_ms: process.started_at_ms,
                    sends: process.producing,
                    receives: process.consuming,
                },
            }
        })
        .collect();
    programs.sort_by_key(|raw| (raw.program.started_ms, raw.program.pid, raw.owner));
    own.names = seen;

    let stats = region.store().shared_stats();
    let store = Store {
        chunk: stats.chunk_size as u64,
        max: stats.max_chunks,
        live: stats.live_chunks,
        sealed: stats.sealed_chunks,
        used: stats.used_bytes,
        unread: stats.unacked_entries,
    };
    // A reset while we read makes all of it worthless.
    region.check_usable()?;

    let snapshot = Snapshot {
        at: Instant::now(),
        at_ms: now_ms(),
        region_id: region.id(),
        channels,
        damaged,
        programs,
    };
    let at_ms = snapshot.at_ms;
    let programs = snapshot
        .programs
        .iter()
        .map(|raw| raw.program.clone())
        .collect();
    let channels = own.tracker.take(snapshot, &names::is_running);
    let state = State {
        status: Status::Ok,
        problem: None,
        read_at_ms: Some(at_ms),
        size,
        used,
        channels,
        programs,
        store,
        events: own.tracker.events(),
        ..empty_state(&shared.config, &shared.name, Status::Ok, String::new())
    };
    let history = own.tracker.history();
    *lock(&shared.region) = Some(Arc::clone(region));
    let mut published = lock(&shared.published);
    published.state = Arc::new(state);
    published.history = history;
    Ok(())
}

/// The names file is only for channels that have no name of their own.
fn shown_name(shared: &Shared, channel: &ChannelStatus) -> Option<String> {
    let label = || shared.config.names.get(&channel.id).cloned();
    channel.name.clone().or_else(label)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

struct Reader {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        lock(&self.shared.signal).stop = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Reader {
    fn region(&self) -> Result<Arc<Region>, Refusal> {
        let region = lock(&self.shared.region).clone();
        region
            .filter(|region| region.check_usable().is_ok())
            .ok_or_else(|| Refusal::Unavailable("The region can't be reached right now.".into()))
    }

    fn missing(channel: u32) -> Refusal {
        Refusal::NotFound(format!("There is no channel {channel}."))
    }

    /// The channel with this number as it is now, if it is still the one that the page shows.
    /// Once a channel has been removed, the next one with a new name gets its number.
    fn channel(&self, region: &Region, id: u32) -> Result<ChannelStatus, Refusal> {
        let list = region.list_channels().map_err(refusal)?;
        let mut all = list.into_iter();
        let now = all
            .find(|now| now.id == id)
            .ok_or_else(|| Self::missing(id))?;
        let name = shown_name(&self.shared, &now);
        let state = self.state();
        let shown = state.channels.iter().find(|shown| shown.id == id);
        if shown.is_some_and(|shown| shown.name != name) {
            let what = "This channel was removed. Another one has its number now.";
            return Err(Refusal::NotFound(what.into()));
        }
        Ok(now)
    }

    fn peek(&self, channel: u32) -> Result<NextMessage, Refusal> {
        let region = self.region()?;
        let info = self.channel(&region, channel)?;
        // Nothing to look at, so don't open the channel.
        if info.head == info.tail {
            return Ok(NextMessage { message: None });
        }
        if info.head > info.tail {
            let what = format!("Channel {channel} is damaged.");
            return Err(Refusal::Unavailable(what));
        }
        // An open ring marks us as a receiver and keeps others from removing the channel, so
        // it lives only for this call. This goes by number, also if the channel has a name, and
        // creates nothing.
        let ring = region
            .view_channel(channel)
            .map_err(refusal)?
            .ok_or_else(|| Self::missing(channel))?;
        let message = ring.peek().map_err(refusal)?;
        drop(ring);
        Ok(NextMessage {
            message: message
                .map(|(meta, data)| text::peeked(meta.message_type, meta.sender_pid, &data)),
        })
    }

    fn enlarge(&self, channel: u32, capacity: u64) -> Result<Grown, Refusal> {
        let not_bigger = |now: u64| {
            Refusal::Invalid(format!(
                "The new size must be a power of two and more than the {now} slots it has."
            ))
        };
        let region = self.region()?;
        let info = self.channel(&region, channel)?;
        let now = info.capacity as u64;
        if !capacity.is_power_of_two() || capacity <= now {
            return Err(not_bigger(now));
        }
        let slots = usize::try_from(capacity).map_err(|_| not_bigger(now))?;
        let key = info
            .name
            .map_or(ChannelKey::from(channel), ChannelKey::from);
        let grown = region.grow_channel(key, slots).map_err(refusal)?;
        lock(&self.shared.signal).soon = true;
        self.shared.wake.notify_all();
        Ok(Grown {
            capacity: grown as u64,
        })
    }
}

/// What to tell whoever asked, when DMXP refuses.
fn refusal(err: io::Error) -> Refusal {
    match DmxpError::from_io(&err) {
        Some(DmxpError::GrowthPending { channel }) => Refusal::Conflict(format!(
            "Channel {channel} still holds messages from before it last grew. \
             Try again once they have been received."
        )),
        Some(DmxpError::OutOfSharedMemory) => {
            Refusal::Conflict("The region has no room for a ring of that size.".into())
        }
        Some(DmxpError::TableFull(what)) => Refusal::Conflict(format!("Too many {what}.")),
        Some(DmxpError::ChannelNotFound { channel, .. }) => {
            Refusal::NotFound(format!("There is no channel {channel}."))
        }
        _ if err.kind() == io::ErrorKind::InvalidInput => Refusal::Invalid(err.to_string()),
        _ => Refusal::Unavailable(err.to_string()),
    }
}

/// A panic in one request becomes an error for that one only.
fn guarded<T>(work: impl FnOnce() -> Result<T, Refusal>) -> Result<T, Refusal> {
    catch_unwind(AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(Refusal::Unavailable("DMXP failed.".into())))
}

impl Source for Reader {
    fn state(&self) -> Arc<State> {
        Arc::clone(&lock(&self.shared.published).state)
    }

    fn history(&self, channel: u32) -> Result<History, Refusal> {
        lock(&self.shared.published)
            .history
            .get(&channel)
            .map(|readings| History {
                readings: readings.clone(),
            })
            .ok_or_else(|| Self::missing(channel))
    }

    fn next_message(&self, channel: u32) -> Result<NextMessage, Refusal> {
        if !self.shared.config.allow_contents {
            let what = "Showing message contents is turned off.";
            return Err(Refusal::NotAllowed(what.into()));
        }
        guarded(|| self.peek(channel))
    }

    fn grow(&self, channel: u32, capacity: u64) -> Result<Grown, Refusal> {
        if !self.shared.config.allow_changes {
            let what = "Changes are turned off.";
            return Err(Refusal::NotAllowed(what.into()));
        }
        guarded(|| self.enlarge(channel, capacity))
    }
}
