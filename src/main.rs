use std::collections::BTreeMap;
use std::io::Write;
use std::process::ExitCode;

use dmxp_webui::args::{self, Command, Options};
use dmxp_webui::http::Server;
use dmxp_webui::reader;

fn main() -> ExitCode {
    let arguments: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(|argument| argument.into_string())
        .collect();
    let command = match arguments {
        Ok(arguments) => args::parse(arguments),
        Err(argument) => Err(format!("argument {argument:?} isn't valid UTF-8")),
    };
    match command {
        Ok(Command::Help) => say(args::HELP.trim_end()),
        Ok(Command::Version) => say(concat!("dmxp-webui ", env!("CARGO_PKG_VERSION"))),
        Ok(Command::Run(options)) => {
            if let Err(message) = run(options) {
                eprintln!("dmxp-webui: {message}");
                return ExitCode::FAILURE;
            }
        }
        Err(message) => {
            eprintln!("dmxp-webui: {message}\nSee dmxp-webui --help.");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

/// Like `println!`, but a closed pipe (`| head`) isn't worth a panic.
fn say(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

fn run(options: Options) -> Result<(), String> {
    let names = match &options.names {
        None => BTreeMap::new(),
        Some(path) => {
            let in_file = |why: String| format!("names file {}: {why}", path.display());
            let text = std::fs::read_to_string(path).map_err(|e| in_file(e.to_string()))?;
            args::parse_names(&text).map_err(in_file)?
        }
    };
    let source = reader::start(reader::Config {
        region: options.region,
        interval: options.every,
        allow_changes: options.allow_changes,
        allow_contents: options.allow_contents,
        names,
    })
    .map_err(|e| format!("can't start reading: {e}"))?;

    let server = Server::bind(options.listen, source.clone())
        .map_err(|e| format!("can't listen on {}: {e}", options.listen))?;
    say(&format!(
        "Showing region {} at http://{}",
        source.state().region,
        server.address()
    ));
    if options.allow_changes {
        say("Changes are allowed: whoever can open the page can grow channels.");
    }
    if options.allow_contents {
        say("Contents are allowed: whoever can open the page can read messages.");
    }
    server
        .run()
        .map_err(|e| format!("the web server stopped: {e}"))
}
