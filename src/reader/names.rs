//! What a program is called, going by its pid.
//!
//! Arguments can hold passwords. So a name is the program's file name, and for an interpreter
//! also the file name of its script or module. Nothing else from the command line.

/// Longest name, in characters.
const MOST: usize = 80;

/// `None` if the system doesn't tell. The pid may come from another container.
pub(super) fn program_name(pid: u32) -> Option<String> {
    let pid = libc::pid_t::try_from(pid).ok().filter(|&pid| pid > 0)?;
    let path = system::path(pid)?;
    name_from(&path, &system::arguments(pid))
}

/// Whether there is a process with this pid.
pub(super) fn is_running(pid: u32) -> bool {
    let Some(pid) = libc::pid_t::try_from(pid).ok().filter(|&pid| pid > 0) else {
        return false;
    };
    // SAFETY: signal 0 only asks whether the process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn file_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

fn name_from(path: &str, arguments: &[String]) -> Option<String> {
    let program = file_name(path.strip_suffix(" (deleted)").unwrap_or(path));
    if program.is_empty() {
        return None;
    }
    // Apple's framework build calls itself "Python".
    let mut name = if program == "Python" {
        "python"
    } else {
        program
    }
    .to_owned();
    if let Some(script) = script(program, arguments.get(1..).unwrap_or_default()) {
        name.push(' ');
        name.push_str(&script);
    }
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MOST)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// The script or module that an interpreter runs, if the arguments leave no doubt.
fn script(program: &str, arguments: &[String]) -> Option<String> {
    // "python3.12" and "Python" are both python.
    let kind = program
        .to_ascii_lowercase()
        .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
        .to_owned();
    let python = matches!(kind.as_str(), "python" | "pypy");
    let shell = matches!(
        kind.as_str(),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish"
    );
    let others = [
        "node", "nodejs", "deno", "bun", "ruby", "perl", "php", "lua", "java", "rscript",
    ];
    if !python && !shell && !others.contains(&kind.as_str()) {
        return None;
    }
    let mut arguments = arguments;
    if matches!(kind.as_str(), "deno" | "bun") && arguments.first().is_some_and(|a| a == "run") {
        arguments = &arguments[1..];
    }
    let mut rest = arguments.iter();
    let mut first = true;
    while let Some(argument) = rest.next() {
        if python && argument == "-m" {
            let module = rest.next()?;
            let plain = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
            return module.chars().all(plain).then(|| module.clone());
        }
        if kind == "java" && argument == "-jar" {
            return rest.next().map(|jar| file_name(jar).to_owned());
        }
        if let Some(option) = argument.strip_prefix('-') {
            // Code on the command line, or from standard input: there is no script, and
            // what follows may be anything.
            let inline: &[char] = if python || shell {
                &['c']
            } else {
                &['e', 'E', 'p', 'r']
            };
            let long = option.trim_start_matches('-');
            let is_short = !option.starts_with('-');
            if option.is_empty()
                || (is_short && kind != "java" && option.contains(inline))
                || long.starts_with("eval")
                || long.starts_with("print")
            {
                return None;
            }
            first = false;
            continue;
        }
        // Right after the interpreter it can only be the script. After options it might be
        // the value of one, so it must look like a script.
        let extensions = [
            ".py", ".js", ".mjs", ".cjs", ".ts", ".rb", ".pl", ".php", ".sh", ".lua", ".jar", ".r",
        ];
        let looks_like_one = extensions.iter().any(|end| argument.ends_with(end));
        let is_address = argument.contains("://");
        return ((first || looks_like_one) && !is_address).then(|| file_name(argument).to_owned());
    }
    None
}

#[cfg(target_os = "linux")]
mod system {
    use std::io::Read;

    pub(super) fn path(pid: libc::pid_t) -> Option<String> {
        let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        Some(path.to_string_lossy().into_owned())
    }

    pub(super) fn arguments(pid: libc::pid_t) -> Vec<String> {
        let mut bytes = Vec::new();
        let read = std::fs::File::open(format!("/proc/{pid}/cmdline"))
            .and_then(|file| file.take(64 * 1024).read_to_end(&mut bytes));
        if read.is_err() {
            return Vec::new();
        }
        bytes
            .split(|&byte| byte == 0)
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect()
    }
}

#[cfg(target_os = "macos")]
mod system {
    pub(super) fn path(pid: libc::pid_t) -> Option<String> {
        let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the buffer is as long as we say.
        let length =
            unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
        let length = usize::try_from(length).ok().filter(|&length| length > 0)?;
        buffer.truncate(length);
        Some(String::from_utf8_lossy(&buffer).into_owned())
    }

    pub(super) fn arguments(pid: libc::pid_t) -> Vec<String> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        // The most that arguments and environment can take on macOS.
        let mut buffer = vec![0u8; 1024 * 1024];
        let mut length = buffer.len();
        // SAFETY: `mib` has three entries, and the buffer is `length` bytes long.
        let result = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buffer.as_mut_ptr().cast(),
                &mut length,
                std::ptr::null_mut(),
                0,
            )
        };
        if result != 0 {
            return Vec::new();
        }
        parse(&buffer[..length.min(buffer.len())])
    }

    /// The count of arguments, the path, padding, the arguments, then the environment,
    /// which we never look at.
    fn parse(bytes: &[u8]) -> Vec<String> {
        let Some((count, rest)) = bytes.split_first_chunk::<4>() else {
            return Vec::new();
        };
        let count = usize::try_from(i32::from_ne_bytes(*count)).unwrap_or(0);
        let Some(path_end) = rest.iter().position(|&byte| byte == 0) else {
            return Vec::new();
        };
        let rest = &rest[path_end..];
        let start = rest
            .iter()
            .position(|&byte| byte != 0)
            .unwrap_or(rest.len());
        rest[start..]
            .split(|&byte| byte == 0)
            .take(count)
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect()
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod system {
    pub(super) fn path(_pid: libc::pid_t) -> Option<String> {
        None
    }

    pub(super) fn arguments(_pid: libc::pid_t) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(path: &str, arguments: &[&str]) -> String {
        let arguments: Vec<String> = arguments.iter().map(|a| a.to_string()).collect();
        name_from(path, &arguments).unwrap()
    }

    #[test]
    fn only_the_file_name_of_an_ordinary_program() {
        let got = name(
            "/opt/x/metrics-agent",
            &["metrics-agent", "--password", "hunter2"],
        );
        assert_eq!(got, "metrics-agent");
        assert_eq!(name("/usr/bin/thing (deleted)", &[]), "thing");
        // The first argument is the program's to choose, and isn't used.
        assert_eq!(
            name("/usr/bin/postgres", &["postgres: admin hunter2"]),
            "postgres"
        );
    }

    #[test]
    fn an_interpreter_shows_its_script_or_module() {
        let py = "/usr/bin/python3.12";
        assert_eq!(
            name(py, &["python", "/home/u/ai.py", "hunter2"]),
            "python3.12 ai.py"
        );
        assert_eq!(
            name(py, &["python", "-u", "-m", "app.worker", "x"]),
            "python3.12 app.worker"
        );
        assert_eq!(
            name(py, &["python", "manage", "serve"]),
            "python3.12 manage"
        );
        assert_eq!(
            name("/bin/node", &["node", "--inspect", "server.js"]),
            "node server.js"
        );
        assert_eq!(
            name("/bin/deno", &["deno", "run", "main.ts"]),
            "deno main.ts"
        );
        let java = ["java", "-Dkey=hunter2", "-jar", "/srv/app.jar", "hunter2"];
        assert_eq!(name("/bin/java", &java), "java app.jar");
        assert_eq!(
            name("/bin/bash", &["bash", "-x", "./run.sh"]),
            "bash run.sh"
        );
    }

    #[test]
    fn no_other_argument_ever_shows() {
        let cases: [(&str, &[&str]); 9] = [
            ("/bin/python3", &["python", "-c", "password='hunter2'"]),
            ("/bin/python3", &["python", "-Ic", "hunter2.py"]),
            ("/bin/bash", &["bash", "-lc", "login hunter2"]),
            ("/bin/node", &["node", "-e", "hunter2"]),
            ("/bin/node", &["node", "--eval", "hunter2.js"]),
            ("/bin/python3", &["python", "--token", "hunter2", "x.py"]),
            ("/bin/java", &["java", "-cp", "hunter2", "Main"]),
            ("/bin/python3", &["python", "-", "hunter2"]),
            ("/bin/deno", &["deno", "run", "https://u:hunter2@host/a.ts"]),
        ];
        for (path, arguments) in cases {
            let got = name(path, arguments);
            assert!(!got.contains("hunter2"), "{arguments:?} gave {got:?}");
            assert!(!got.contains(' '), "{arguments:?} gave {got:?}");
        }
    }

    #[test]
    fn names_are_short_and_printable() {
        let got = name(&format!("/bin/a\u{1b}[31m\n{}", "b".repeat(200)), &[]);
        assert_eq!(got.chars().count(), MOST);
        assert!(got.chars().all(|c| !c.is_control()));
        assert_eq!(name_from("", &[]), None);
    }

    #[test]
    fn a_running_script_is_named_without_its_arguments() {
        let script = std::env::temp_dir().join(format!("dmxp_name_{}.sh", std::process::id()));
        std::fs::write(&script, "read line\n").unwrap();
        let mut child = std::process::Command::new("/bin/bash")
            .arg(&script)
            .arg("hunter2")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let file = script.file_name().unwrap().to_str().unwrap();
        // The process shows its parent's name until it has started the new program.
        let began = std::time::Instant::now();
        let mut got = None;
        while began.elapsed().as_secs() < 5
            && !got.as_ref().is_some_and(|n: &String| n.ends_with(file))
        {
            got = program_name(child.id());
        }
        let running = is_running(child.id());
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&script);
        assert_eq!(got.as_deref(), Some(format!("bash {file}").as_str()));
        assert!(running && !is_running(child.id()));
        assert!(!is_running(0) && !is_running(u32::MAX));
    }
}
