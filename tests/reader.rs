//! The reader against real regions. Each test has a region of its own.
//!
//! Programs that come and go have to be processes of their own, because a process shares one
//! `Region` among all its handles. A child is this test binary, run again as `child_process`.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dmxp::Core::region::RegionName;
use dmxp::{ChannelBuilder, ChannelKey, Consumer, Producer, Region};
use dmxp_webui::api::{EventKind, Refusal, Source, State, Status, HISTORY};
use dmxp_webui::reader::{start, Config};

const SIZE: usize = 8 * 1024 * 1024;
const PATIENCE: Duration = Duration::from_secs(10);
const SHORT: Duration = Duration::from_millis(20);
const CHILD: &str = "DMXP_WEBUI_CHILD";
const MARK: &str = "@@";

/// A region that is removed, with its lock files, however the test ends.
struct TestRegion(String);

impl TestRegion {
    fn new(tag: &str) -> Self {
        Self(format!("wr{}_{tag}", std::process::id()))
    }

    fn lock_dir(&self) -> std::path::PathBuf {
        RegionName::new(&self.0).unwrap().lock_dir().unwrap()
    }

    fn builder(&self, channel: impl Into<ChannelKey>) -> ChannelBuilder {
        ChannelBuilder::new(channel)
            .region(&self.0)
            .region_size(SIZE)
    }

    fn producer(&self, channel: impl Into<ChannelKey>, capacity: usize) -> Producer {
        self.builder(channel).capacity(capacity).producer().unwrap()
    }

    fn consumer(&self, channel: impl Into<ChannelKey>) -> Consumer {
        self.builder(channel).consumer().unwrap()
    }

    fn reader(&self, interval: Duration, allowed: bool) -> Arc<dyn Source> {
        start(Config {
            region: Some(self.0.clone()),
            interval,
            allow_changes: allowed,
            allow_contents: allowed,
            names: BTreeMap::from([(0, "jobs".to_owned()), (255, "a label".to_owned())]),
        })
        .unwrap()
    }
}

impl Drop for TestRegion {
    fn drop(&mut self) {
        let _ = Region::reset(&self.0, true);
        let _ = std::fs::remove_dir_all(self.lock_dir());
    }
}

/// Wait until the state is as wanted.
fn until(source: &Arc<dyn Source>, what: &str, wanted: impl Fn(&State) -> bool) -> Arc<State> {
    let began = Instant::now();
    loop {
        let state = source.state();
        if wanted(&state) {
            return state;
        }
        assert!(began.elapsed() < PATIENCE, "no {what}: {state:#?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn read_once(source: &Arc<dyn Source>) -> Arc<State> {
    until(source, "reading", |state| state.status == Status::Ok)
}

fn texts(state: &State) -> Vec<&str> {
    state.events.iter().rev().map(|e| e.text.as_str()).collect()
}

/// Not a test: what a child process runs.
#[test]
fn child_process() {
    let Ok(region) = std::env::var(CHILD) else {
        return;
    };
    let region = TestRegion(region);
    let mut producer = None;
    let mut consumer = None;
    for line in std::io::stdin().lines().map_while(Result::ok) {
        match line.as_str() {
            "produce" => producer = Some(region.producer(0, 8)),
            "consume" => consumer = Some(region.consumer(0)),
            "close" => {
                producer = None;
                consumer = None;
            }
            _ => break,
        }
        println!("{MARK}done");
    }
    drop((producer, consumer));
    // The region belongs to the parent.
    std::mem::forget(region);
}

struct TestChild {
    process: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl TestChild {
    fn new(region: &TestRegion) -> Self {
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(["child_process", "--exact", "--nocapture"])
            .env(CHILD, &region.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            stdin: process.stdin.take().unwrap(),
            stdout: BufReader::new(process.stdout.take().unwrap()),
            process,
        }
    }

    fn pid(&self) -> u32 {
        self.process.id()
    }

    fn ask(&mut self, command: &str) {
        writeln!(self.stdin, "{command}").unwrap();
        let mut line = String::new();
        // The test harness prints lines of its own.
        while !line.contains(MARK) {
            line.clear();
            assert_ne!(self.stdout.read_line(&mut line).unwrap(), 0, "child ended");
        }
    }

    fn kill(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Drop for TestChild {
    fn drop(&mut self) {
        self.kill();
    }
}

#[test]
fn waits_for_the_region_then_follows_it() {
    let region = TestRegion::new("follow");
    let reader = region.reader(SHORT, false);
    let state = until(&reader, "answer", |s| {
        s.problem
            .as_deref()
            .is_some_and(|p| p.contains("no region"))
    });
    assert_eq!((state.status, state.read_at_ms), (Status::Waiting, None));
    std::thread::sleep(SHORT * 3);
    assert!(!region.lock_dir().exists(), "looking must create nothing");
    assert!(matches!(reader.history(0), Err(Refusal::NotFound(_))));

    let producer = region.producer(0, 1024);
    let state = read_once(&reader);
    assert_eq!(state.size, SIZE as u64);
    assert!(state.used > 0 && state.used <= state.size);
    // This process is the reader's own, so it isn't listed.
    assert!(state.programs.is_empty() && state.events.is_empty());

    let began = Instant::now();
    loop {
        producer.send(b"x").unwrap();
        let state = reader.state();
        let channel = state.channels.first();
        let history = reader.history(0).map_or(0, |h| h.readings.len());
        assert!(history <= HISTORY);
        if history == HISTORY && channel.is_some_and(|c| c.sent_rate > Some(0.0)) {
            let channel = channel.unwrap();
            assert_eq!(channel.name.as_deref(), Some("jobs"));
            assert_eq!(channel.received_rate, Some(0.0));
            assert!(channel.net_rate > 0.0 && channel.grew_by > 0 && !channel.quiet);
            break;
        }
        assert!(began.elapsed() < PATIENCE);
        std::thread::sleep(Duration::from_millis(5));
    }
    let sent = reader.state().channels[0].tail;
    let state = until(&reader, "quiet", |s| s.channels[0].quiet);
    assert!(state.channels[0].tail >= sent);
    assert_eq!(
        state.channels[0].tail - state.channels[0].head,
        state.channels[0].tail
    );
}

#[test]
fn a_reset_region_starts_afresh() {
    let region = TestRegion::new("reset");
    let producer = region.producer(0, 8);
    for _ in 0..3 {
        producer.send(b"old").unwrap();
    }
    let reader = region.reader(SHORT, false);
    until(&reader, "history", |_| {
        reader.history(0).is_ok_and(|h| h.readings.len() > 5)
    });
    drop(producer);
    Region::reset(&region.0, true).unwrap();
    let state = until(&reader, "waiting", |s| s.status == Status::Waiting);
    assert!(state.channels.is_empty() && state.read_at_ms.is_none());
    assert!(reader.history(0).is_err());

    let producer = region.producer(0, 8);
    producer.send(b"new").unwrap();
    let state = until(&reader, "new region", |s| {
        s.status == Status::Ok && s.channels.first().is_some_and(|c| c.tail == 1)
    });
    assert!(state.events.is_empty(), "{:?}", texts(&state));
}

#[test]
fn trouble_keeps_the_last_numbers() {
    let region = TestRegion::new("trouble");
    let producer = region.producer(0, 8);
    producer.send(b"kept").unwrap();
    let reader = region.reader(SHORT, true);
    read_once(&reader);
    // DMXP refuses to go on once its lock file has been replaced.
    std::fs::remove_file(region.lock_dir().join("admin.lock")).unwrap();
    let state = until(&reader, "trouble", |s| s.status == Status::Unreachable);
    assert_eq!(state.channels[0].tail, 1);
    assert!(state.read_at_ms.is_some() && state.problem.is_some());
    assert!(reader.history(0).is_ok());
    assert!(matches!(
        reader.next_message(0),
        Err(Refusal::Unavailable(_))
    ));
    assert!(matches!(reader.grow(0, 16), Err(Refusal::Unavailable(_))));
}

#[test]
fn programs_join_leave_and_crash() {
    let region = TestRegion::new("programs");
    let mine = Region::open(&region.0, SIZE).unwrap();
    let _producer = region.producer(0, 8);
    let reader = region.reader(SHORT, false);
    read_once(&reader);

    let mut child = TestChild::new(&region);
    child.ask("consume");
    let pid = child.pid();
    let state = until(&reader, "join", |s| {
        s.programs.iter().any(|p| p.receives == [0])
    });
    let program = &state.programs[0];
    assert_eq!((state.programs.len(), program.pid), (1, pid));
    // The file name of this test binary, and nothing of its arguments.
    let name = program.name.clone().expect("our own child has a name");
    let binary = std::env::current_exe().unwrap();
    assert!(binary
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with(&name));
    assert!(texts(&state).contains(&format!("{name} joined (pid {pid})").as_str()));

    child.ask("close");
    let state = until(&reader, "leaving", |s| s.programs.is_empty());
    let left = format!("{name} left (pid {pid}). Nothing receives from jobs now.");
    assert_eq!(texts(&state).last(), Some(&left.as_str()));
    assert_eq!(state.events[0].kind, EventKind::Left);

    let mut child = TestChild::new(&region);
    child.ask("consume");
    let pid = child.pid();
    until(&reader, "join", |s| {
        s.programs.iter().any(|p| p.pid == pid && p.receives == [0])
    });
    // While we hold the lock, DMXP can't clean up, and the reader waits inside a reading.
    // So that reading sees the dead program.
    let guard = mine.lock_admin().unwrap();
    child.kill();
    std::thread::sleep(SHORT * 8);
    drop(guard);
    let state = until(&reader, "crash", |s| {
        s.events.iter().any(|e| e.kind == EventKind::Crashed)
    });
    let text = &state.events[0].text;
    assert!(text.contains("crashed") && text.ends_with("Nothing receives from jobs now."));
    let state = until(&reader, "cleanup", |s| s.programs.is_empty());
    let crashes = state.events.iter().filter(|e| e.kind == EventKind::Crashed);
    assert_eq!(crashes.count(), 1);
}

#[test]
fn growing_is_refused_or_done() {
    let region = TestRegion::new("grow");
    let producer = region.producer(0, 8);
    for _ in 0..8 {
        producer.send(b"x").unwrap();
    }
    let closed = region.reader(SHORT, false);
    read_once(&closed);
    assert!(matches!(closed.grow(0, 16), Err(Refusal::NotAllowed(_))));
    drop(closed);

    // So long an interval that only the growth itself can bring the next reading.
    let reader = region.reader(Duration::from_secs(600), true);
    read_once(&reader);
    for wrong in [0, 3, 4, 8, 24] {
        assert!(
            matches!(reader.grow(0, wrong), Err(Refusal::Invalid(_))),
            "{wrong}"
        );
    }
    assert!(matches!(reader.grow(5, 16), Err(Refusal::NotFound(_))));
    assert!(matches!(reader.grow(0, 1 << 20), Err(Refusal::Conflict(_))));
    assert!(matches!(
        reader.grow(0, 1 << 63),
        Err(Refusal::Conflict(_) | Refusal::Invalid(_))
    ));
    assert_eq!(reader.grow(0, 16).unwrap().capacity, 16);
    let state = until(&reader, "bigger channel", |s| s.channels[0].capacity == 16);
    assert!(
        texts(&state).contains(&"jobs grew to 16 slots"),
        "{:?}",
        texts(&state)
    );
    // The eight messages from before are still unread.
    assert_eq!(state.channels[0].in_old_ring, 8);
    match reader.grow(0, 32) {
        Err(Refusal::Conflict(why)) => assert!(why.contains("Try again"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn looking_takes_nothing_and_leaves_nothing_open() {
    let region = TestRegion::new("peek");
    let mine = Region::open(&region.0, SIZE).unwrap();
    let producer = region.producer(0, 8);
    let closed = region.reader(SHORT, false);
    read_once(&closed);
    assert!(matches!(
        closed.next_message(0),
        Err(Refusal::NotAllowed(_))
    ));
    drop(closed);

    let reader = region.reader(SHORT, true);
    read_once(&reader);
    assert!(reader.next_message(0).unwrap().message.is_none());
    assert!(matches!(reader.next_message(5), Err(Refusal::NotFound(_))));

    producer.send(b"first").unwrap();
    for _ in 0..2 {
        let message = reader.next_message(0).unwrap().message.unwrap();
        assert_eq!((message.text.as_str(), message.size), ("first", 5));
        assert_eq!(message.sender_pid, std::process::id());
    }
    let consumer = region.consumer(0);
    assert_eq!(consumer.try_receive().unwrap().unwrap(), b"first");
    drop(consumer);

    // Too large for a slot, so it comes from the store.
    producer.send(vec![0xff; 5000]).unwrap();
    let message = reader.next_message(0).unwrap().message.unwrap();
    assert!(message.is_hex && message.is_cut);
    assert_eq!((message.size, message.text.len()), (5000, 4096));

    // Anything of ours still open would make this fail.
    drop(producer);
    mine.remove_channel(0).unwrap();
    let state = until(&reader, "removal", |s| s.channels.is_empty());
    assert_eq!(texts(&state), ["jobs was removed"]);
}

#[test]
fn a_name_in_the_region_wins_over_the_file() {
    let region = TestRegion::new("names");
    // The longest name, one that looks like markup, and right-to-left text.
    let names = [
        "é".repeat(32),
        "<img src=x onerror=alert(1)>".to_owned(),
        "מהיר".to_owned(),
    ];
    let _open: Vec<Producer> = names.iter().map(|n| region.producer(&**n, 8)).collect();
    // The file calls 0 "jobs" and 255 something else.
    let _numbers = [region.producer(0, 8), region.producer(7, 8)];
    let reader = region.reader(SHORT, false);
    let state = read_once(&reader);
    let shown: Vec<_> = state
        .channels
        .iter()
        .map(|c| (c.id, c.name.as_deref()))
        .collect();
    let expected = [
        (0, Some("jobs")),
        (7, None),
        (253, Some(&*names[2])),
        (254, Some(&*names[1])),
        (255, Some(&*names[0])),
    ];
    assert_eq!(shown, expected);
}

#[test]
fn a_number_that_another_channel_got_is_another_channel() {
    let region = TestRegion::new("reuse");
    let mine = Region::open(&region.0, SIZE).unwrap();
    region.producer("first", 8).send(b"old").unwrap();
    let reader = region.reader(SHORT, false);
    until(&reader, "history", |_| {
        reader.history(255).is_ok_and(|h| h.readings.len() > 5)
    });
    mine.remove_channel("first").unwrap();
    let _open = region.producer("second", 8);
    let state = until(&reader, "new channel", |s| {
        s.channels
            .first()
            .is_some_and(|c| c.name.as_deref() == Some("second"))
    });
    assert_eq!(state.channels[0].id, 255);
    assert_eq!(texts(&state), ["first was removed", "second was created"]);
}

#[test]
fn a_named_channel_is_looked_at_and_grown() {
    let region = TestRegion::new("named");
    let producer = region.producer("jobs here", 8);
    producer.send(b"first").unwrap();
    // Receiving from it by its number is refused, looking isn't.
    assert!(region.builder(255).consumer().is_err());
    let reader = region.reader(Duration::from_secs(600), true);
    read_once(&reader);
    for _ in 0..2 {
        let message = reader.next_message(255).unwrap().message.unwrap();
        assert_eq!(message.text, "first");
    }
    for missing in [0, 254] {
        assert!(matches!(
            reader.next_message(missing),
            Err(Refusal::NotFound(_))
        ));
        assert!(matches!(
            reader.grow(missing, 16),
            Err(Refusal::NotFound(_))
        ));
    }
    let mine = Region::open(&region.0, SIZE).unwrap();
    assert_eq!(mine.list_channels().unwrap().len(), 1);
    assert_eq!(reader.grow(255, 16).unwrap().capacity, 16);
    until(&reader, "growth", |s| s.channels[0].capacity == 16);

    let consumer = region.consumer("jobs here");
    assert_eq!(consumer.try_receive().unwrap().unwrap(), b"first");
    assert!(consumer.try_receive().unwrap().is_none());
    drop((producer, consumer));

    // The page still shows the old channel. Its number means another one now.
    mine.remove_channel("jobs here").unwrap();
    region.producer("private", 8).send(b"secret").unwrap();
    assert!(matches!(
        reader.next_message(255),
        Err(Refusal::NotFound(_))
    ));
    assert!(matches!(reader.grow(255, 32), Err(Refusal::NotFound(_))));
    assert_eq!(mine.list_channels().unwrap()[0].capacity, 8);
}

/// The page reckons with these to say how much memory a ring takes.
#[test]
fn the_page_knows_the_sizes() {
    use dmxp::MPMC::Buffer::{layout::DATA_OFFSET, Slot};
    let slot = std::mem::size_of::<Slot>();
    let line = format!("const SLOT = {slot}, MB = 1048576, TABLES = {DATA_OFFSET},");
    for file in [
        include_str!("../web/app.js"),
        include_str!("../dev/mock.mjs"),
    ] {
        assert!(file.contains(&line), "expected {line}");
    }
}
