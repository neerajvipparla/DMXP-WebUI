//! The command line and the names file.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

pub const HELP: &str = "\
Shows what goes on in a DMXP region, in the browser.

Usage: dmxp-webui [options]

  --region NAME       the region to show (default: DMXP_REGION, or DMXP's default)
  --listen ADDRESS    127.0.0.1 or [::1] with a port (default: 127.0.0.1:7780)
  --every SECONDS     how often to read the region, 1 to 3600 (default: 15)
  --names FILE        labels for channels that have only a number, one per line,
                      like `1 jobs`
  --allow-changes     let the page grow channels
  --allow-contents    let the page show message contents
  --help              show this
  --version           show the version

There is no login. Every local user of this machine who can reach the port can see
the page, so --allow-contents and --allow-changes extend to all of them, although
the region itself is only readable by its owner.
";

/// The longest name, in characters.
const MAX_NAME: usize = 80;

/// DMXP has 256 channels.
const MAX_CHANNEL: u32 = 255;

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Version,
    Run(Options),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub region: Option<String>,
    pub listen: SocketAddr,
    pub every: Duration,
    pub names: Option<PathBuf>,
    pub allow_changes: bool,
    pub allow_contents: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            region: None,
            listen: SocketAddr::from(([127, 0, 0, 1], 7780)),
            every: Duration::from_secs(15),
            names: None,
            allow_changes: false,
            allow_contents: false,
        }
    }
}

/// Parse the arguments after the program's name.
pub fn parse(arguments: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut arguments = arguments.into_iter();
    let mut options = Options::default();
    while let Some(argument) = arguments.next() {
        let (name, attached) = match argument.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (argument.as_str(), None),
        };
        let mut value = || {
            attached
                .clone()
                .or_else(|| arguments.next().filter(|next| !next.starts_with("--")))
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match name {
            "--region" => options.region = Some(value()?),
            "--listen" => {
                let text = value()?;
                options.listen = text.parse().map_err(|_| {
                    format!("--listen needs an address like 127.0.0.1:7780, not {text:?}")
                })?;
            }
            "--every" => {
                let text = value()?;
                let seconds = text
                    .parse()
                    .ok()
                    .filter(|seconds| (1..=3600).contains(seconds))
                    .ok_or_else(|| format!("--every needs 1 to 3600 seconds, not {text:?}"))?;
                options.every = Duration::from_secs(seconds);
            }
            "--names" => options.names = Some(value()?.into()),
            "--allow-changes" if attached.is_none() => options.allow_changes = true,
            "--allow-contents" if attached.is_none() => options.allow_contents = true,
            "--help" if attached.is_none() => return Ok(Command::Help),
            "--version" if attached.is_none() => return Ok(Command::Version),
            _ => return Err(format!("unknown argument {argument:?}")),
        }
    }
    Ok(Command::Run(options))
}

/// Read a names file: `1 jobs` per line. Blank lines and lines that start with `#` don't count.
pub fn parse_names(text: &str) -> Result<BTreeMap<u32, String>, String> {
    let mut names = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |why: &str| format!("line {}: {why}", index + 1);
        let (id, name) = line
            .split_once(char::is_whitespace)
            .ok_or_else(|| bad("expected a channel number and a name"))?;
        let id: u32 = id
            .parse()
            .ok()
            .filter(|number: &u32| *number <= MAX_CHANNEL && id.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(|| bad("expected a channel number from 0 to 255"))?;
        let name = name.trim();
        if name.chars().count() > MAX_NAME {
            return Err(bad("the name is longer than 80 characters"));
        }
        if name.chars().any(char::is_control) {
            return Err(bad("the name has a control character"));
        }
        if names.insert(id, name.to_owned()).is_some() {
            return Err(bad("this channel already has a name"));
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(line: &str) -> Result<Command, String> {
        parse(line.split_whitespace().map(str::to_owned))
    }

    fn options(line: &str) -> Options {
        match run(line) {
            Ok(Command::Run(options)) => options,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn defaults() {
        let options = options("");
        assert_eq!(options, Options::default());
        assert_eq!(options.listen.to_string(), "127.0.0.1:7780");
        assert_eq!(options.every, Duration::from_secs(15));
    }

    #[test]
    fn both_ways_to_give_a_value() {
        let spaced = options("--region a --listen [::1]:0 --every 1 --names n.txt");
        let joined = options("--region=a --listen=[::1]:0 --every=1 --names=n.txt");
        assert_eq!(spaced, joined);
        assert_eq!(spaced.region.as_deref(), Some("a"));
        assert_eq!(spaced.listen.to_string(), "[::1]:0");
        assert_eq!(spaced.every, Duration::from_secs(1));
        assert_eq!(spaced.names, Some("n.txt".into()));
        assert!(!spaced.allow_changes && !spaced.allow_contents);
    }

    #[test]
    fn flags() {
        assert!(options("--allow-changes").allow_changes);
        assert!(!options("--allow-changes").allow_contents);
        assert!(options("--allow-contents").allow_contents);
        assert_eq!(run("--help"), Ok(Command::Help));
        assert_eq!(run("--version"), Ok(Command::Version));
        assert_eq!(options("--every 3600").every, Duration::from_secs(3600));
    }

    #[test]
    fn refused() {
        for line in [
            "--nope",
            "extra",
            "-h",
            "--region",
            "--region=",
            "--region --allow-changes",
            "--every 0",
            "--every 3601",
            "--every 1.5",
            "--every -1",
            "--listen localhost:7780",
            "--listen 127.0.0.1",
            "--allow-changes=false",
            "--allow-contents=1",
            "--help=x",
        ] {
            assert!(run(line).is_err(), "{line}");
        }
    }

    #[test]
    fn names_file() {
        let names = parse_names("# queues\r\n\n1 jobs\r\n  255\tdead letters  \n0 a#b\n").unwrap();
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            [
                (0, "a#b".to_owned()),
                (1, "jobs".to_owned()),
                (255, "dead letters".to_owned())
            ]
        );
        assert!(parse_names(&format!("1 {}", "é".repeat(80))).is_ok());
    }

    #[test]
    fn bad_names_name_the_line() {
        let long = format!("2 {}", "a".repeat(81));
        for bad in [
            "2",
            "jobs",
            "x jobs",
            "+2 jobs",
            "-2 jobs",
            "256 jobs",
            "1 again",
            "2 be\u{7}ll",
            "2 esc\u{1b}[31m",
            long.as_str(),
        ] {
            let error = parse_names(&format!("1 jobs\n# note\n{bad}\n")).unwrap_err();
            assert!(error.starts_with("line 3:"), "{bad:?}: {error}");
        }
    }
}
