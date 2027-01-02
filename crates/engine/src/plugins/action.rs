//! Fills in a plugin's templates and carries out the one thing it does.
use super::manifest::{AskKind, Part, parts};
use super::{Answers, Plugin};
use crate::events::Happening;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// The most a list of files may add to a program's arguments: a Windows batch file takes 8191 characters in all.
const LONGEST_DETAILS: usize = 6000;

/// A script may copy a film to a slow place, but one that hangs must end some day.
const LONGEST_RUN: Duration = Duration::from_secs(12 * 3600);

/// How much of a program's error output is kept while it runs.
const MOST_SAID: u64 = 16 << 20;

/// The longest reason that is shown.
const LONGEST_REASON: usize = 260;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Web { method: String, url: String, headers: Vec<(String, String)>, body: Option<(&'static str, String)> },
    Run { program: PathBuf, args: Vec<String>, env: Vec<(String, String)>, input: String },
}

/// Why something did not work, and whether it may work a little later.
#[derive(Debug)]
pub struct Trouble {
    pub reason: String,
    pub passing: bool,
}

/// The values a plugin's templates are filled in with.
pub struct Values<'a> {
    pub plugin: &'a Plugin,
    pub answers: &'a Answers,
    pub happening: Option<&'a Happening>,
}

impl Values<'_> {
    pub fn answer(&self, id: &str) -> String {
        let given = self.answers.get(id).map(|text| text.trim());
        let usual = || self.plugin.manifest.ask.iter().find(|ask| ask.id == id).map_or("", |ask| &ask.value);
        given.unwrap_or_else(usual).to_owned()
    }

    fn value(&self, name: &str) -> Value {
        if let Some(ask) = self.plugin.manifest.ask.iter().find(|ask| ask.id == name) {
            let answer = self.answer(name);
            return if ask.kind == AskKind::Switch { (answer == "true").into() } else { answer.into() };
        }
        match (name, self.happening) {
            ("plugin", _) => self.plugin.folder.as_ref().map_or(String::new(), |f| f.to_string_lossy().into_owned()).into(),
            ("details", Some(happening)) => Value::Object(happening.details.clone()),
            (_, Some(happening)) => happening.details.get(name).cloned().unwrap_or(Value::Null),
            _ => Value::Null,
        }
    }

    fn text(&self, name: &str, filter: &str) -> String {
        let text = plain(&self.value(name), ", ");
        match filter {
            "host" => text.split_once("://").map_or(text.as_str(), |(_, rest)| rest).trim_end_matches('/').to_owned(),
            "secure" => (!text.starts_with("http://")).to_string(),
            // To Slack, `<!channel>` in a disc's name would be a call to everyone.
            "slack" => text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"),
            _ => text,
        }
    }

    pub fn fill(&self, template: &str) -> String {
        parts(template).into_iter().map(|part| match part {
            Part::Text(text) => text.to_owned(),
            Part::Name { name, filter } => self.text(name, filter),
        }).collect()
    }

    /// An address: what is put into the middle of it must not change where it leads.
    fn fill_url(&self, template: &str) -> String {
        parts(template).into_iter().enumerate().map(|(index, part)| match part {
            Part::Text(text) => text.to_owned(),
            Part::Name { name, filter } if index == 0 => self.text(name, filter),
            Part::Name { name, filter } => escape(&self.text(name, filter)),
        }).collect()
    }

    /// Whether a text consists of names, and nothing was filled in for any of them.
    fn is_blank(&self, template: &str) -> bool {
        let mut names = parts(template).into_iter().filter_map(|p| if let Part::Name { name, filter } = p { Some((name, filter)) } else { None }).peekable();
        names.peek().is_some() && names.all(|(name, filter)| self.text(name, filter).is_empty())
    }

    /// A text that is a single name keeps the value's type. Entries without a value are left out.
    fn fill_json(&self, template: &Value) -> Value {
        match template {
            Value::String(text) => match parts(text)[..] {
                [Part::Name { name, filter: "" }] => self.value(name),
                _ => self.fill(text).into(),
            },
            Value::Array(items) => items.iter().map(|item| self.fill_json(item)).collect(),
            Value::Object(map) => {
                let filled = map.iter().filter(|(_, item)| !item.as_str().is_some_and(|text| self.is_blank(text)));
                filled.map(|(key, item)| (key.clone(), self.fill_json(item))).collect()
            }
            other => other.clone(),
        }
    }

    /// Everything that has to be there before it can be sent.
    pub fn missing(&self) -> Option<String> {
        let ask = self.plugin.manifest.ask.iter().find(|ask| !ask.optional && ask.kind != AskKind::Switch && ask.kind != AskKind::Choice && self.answer(&ask.id).is_empty())?;
        Some(format!("“{}” is still empty", ask.label))
    }

    pub fn action(&self) -> Result<Action, String> {
        if let Some(missing) = self.missing() {
            return Err(missing);
        }
        let manifest = &self.plugin.manifest;
        if let Some(send) = &manifest.send {
            let url = self.fill_url(&send.url);
            if !url.starts_with("https://") && !url.starts_with("http://") {
                return Err("The address has to begin with https:// or http://".into());
            }
            let headers = send.headers.iter().filter(|(_, value)| !self.is_blank(value)).map(|(name, value)| (name.clone(), self.fill(value)));
            let json = send.json.as_ref().map(|json| ("application/json", self.fill_json(json).to_string()));
            let body = json.or_else(|| send.text.as_ref().map(|text| ("text/plain; charset=utf-8", self.fill(text))));
            return Ok(Action::Web { method: send.method.clone(), url, headers: headers.collect(), body });
        }
        let Some(run) = &manifest.run else { return Err("It does nothing".into()) };
        let details = self.happening.map(|h| h.details.clone()).unwrap_or_default();
        // A list of very many files would keep the program from starting; it is in the input too.
        let program = self.fill(&run.program);
        let batch = is_batch(&program);
        let env = details.iter().map(|(name, value)| {
            let text = plain(value, "\n").replace('\0', "");
            (format!("MRR_{}", name.to_uppercase()), if batch { tame(&text) } else { text })
        });
        // Python would put its cache into the plugin's folder, which counts as a change of the plugin.
        let env = env.filter(|(_, value)| value.len() < 30_000).chain(self.plugin.folder.iter().map(|_| ("PYTHONDONTWRITEBYTECODE".into(), "1".into())));
        let input = Value::Object(details.clone()).to_string();
        let mut short = self.happening.cloned();
        if let Some(happening) = short.as_mut().filter(|_| input.len() > LONGEST_DETAILS) {
            happening.details.remove("files");
        }
        let short = Values { happening: short.as_ref(), ..*self };
        Ok(Action::Run {
            program: program.into(),
            args: run.args.iter().map(|arg| if batch { short.fill_batch(arg) } else { short.fill(arg) }.replace('\0', "")).collect(),
            env: env.collect(),
            input,
        })
    }

    /// An argument for a Windows batch file: what comes from a disc must not be taken for commands there.
    fn fill_batch(&self, template: &str) -> String {
        parts(template).into_iter().map(|part| match part {
            Part::Text(text) => text.to_owned(),
            // JSON can spell these letters differently, so nothing is lost.
            Part::Name { name: "details", .. } => {
                let json = self.text("details", "");
                json.chars().map(|c| if "&|<>^%()".contains(c) { format!("\\u{:04x}", u32::from(c)) } else { c.to_string() }).collect()
            }
            Part::Name { name, filter } if self.happening.is_some_and(|h| h.details.contains_key(name)) => tame(&self.text(name, filter)),
            Part::Name { name, filter } => self.text(name, filter),
        }).collect()
    }

    /// Where it sends to or what it runs, for the user to agree to. Fields are filled in, so that an address that is the
    /// preset of a field is seen; the user's own secrets and what is only known later stay names.
    pub fn preview(&self) -> String {
        let fill = |template: &str, address: bool| parts(template).into_iter().enumerate().map(|(index, part)| {
            let (name, filter) = match part {
                Part::Text(text) => return text.to_owned(),
                Part::Name { name, filter } => (name, filter),
            };
            let own = |ask: &&super::Ask| ask.id == name && !(ask.kind == AskKind::Secret && self.answer(name) != ask.value);
            let known = name == "plugin" || self.plugin.manifest.ask.iter().any(|ask| own(&ask));
            match self.text(name, filter) {
                text if !known || text.is_empty() => format!("{{{name}}}"),
                text if address && index > 0 => escape(&text),
                text => text,
            }
        }).collect::<String>();
        match (&self.plugin.manifest.send, &self.plugin.manifest.run) {
            (Some(send), _) => format!("{} {}", send.method, fill(&send.url, true)),
            (_, Some(run)) => {
                let words = std::iter::once(&run.program).chain(&run.args).map(|word| fill(word, false));
                // Quoted, so that it can be seen where each begins.
                words.map(|word| if word.is_empty() || word.contains(char::is_whitespace) { format!("\"{word}\"") } else { word }).collect::<Vec<_>>().join(" ")
            }
            _ => String::new(),
        }
    }

    /// Takes the user's secrets out of an error message, also when a service repeats only a part of a link, and shortens it.
    pub fn redact(&self, mut text: String) -> String {
        let mut secrets = Vec::new();
        for ask in self.plugin.manifest.ask.iter().filter(|ask| matches!(ask.kind, AskKind::Secret | AskKind::Channel)) {
            let answer = self.answer(&ask.id);
            if let Some((_, rest)) = answer.split_once("://") {
                let (host, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
                let login = host.rsplit_once('@').map_or("", |(login, _)| login);
                let pieces = login.split(':').chain(path.split(['/', '?', '&', '=', '#']));
                // Shorter ones are no secret, and would tear words apart.
                secrets.extend(pieces.filter(|piece| piece.chars().count() >= 4).map(str::to_owned));
            }
            secrets.push(answer);
        }
        let other_forms: Vec<_> = secrets.iter().flat_map(|secret| [escape(secret), unescape(secret)]).collect();
        secrets.extend(other_forms);
        secrets.retain(|secret| !secret.is_empty());
        secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        for secret in secrets {
            text = text.replace(&secret, "…");
        }
        // Only now: a secret that was cut in two would not be found.
        if text.chars().count() > LONGEST_REASON { text.chars().take(LONGEST_REASON).chain(['…']).collect() } else { text }
    }
}

fn plain(value: &Value, between: &str) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(|item| plain(item, between)).collect::<Vec<_>>().join(between),
        other => other.to_string(),
    }
}

fn escape(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

fn unescape(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let code = after.get(..2).filter(|_| first == b'%').and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        bytes.push(code.unwrap_or(first));
        rest = if code.is_some() { &after[2..] } else { after };
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn is_batch(program: &str) -> bool {
    std::path::Path::new(program).extension().is_some_and(|e| e.eq_ignore_ascii_case("bat") || e.eq_ignore_ascii_case("cmd"))
}

/// A text for a Windows batch file. That puts variables into its lines before it reads them, so a disc called `X&del *`
/// would be a command. `)` ends a block, and is only taken when a command could follow.
fn tame(text: &str) -> String {
    let mut tamed = String::new();
    for (at, c) in text.char_indices() {
        let ends_block = || text[at + 1..].trim_start_matches(|c: char| c.is_whitespace() || ",;=".contains(c)).get(..4).is_some_and(|word| word.eq_ignore_ascii_case("else"));
        tamed.push(match c {
            '&' | '|' | '<' | '>' | '^' | '%' | '"' => '_',
            '\n' | '\r' => ';',
            ')' if ends_block() => '_',
            other => other,
        });
    }
    tamed
}

impl Action {
    /// Does it, and waits until it is done.
    pub fn perform(&self) -> Result<(), Trouble> {
        match self {
            Self::Web { method, url, headers, body } => web(method, url, headers, body.as_ref()),
            Self::Run { program, args, env, input } => run(program, args, env, input, LONGEST_RUN),
        }
    }
}

fn web(method: &str, url: &str, headers: &[(String, String)], body: Option<&(&'static str, String)>) -> Result<(), Trouble> {
    let config = ureq::Agent::config_builder()
        .tls_config(mrr_cdda::tls())
        .timeout_global(Some(Duration::from_secs(15)))
        .user_agent(concat!("MrRipper/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        // What was sent to one address is not for another.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .build();
    let wrong = |reason: String| Trouble { reason, passing: false };
    let mut request = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if let Some((kind, _)) = body {
        request = request.header("Content-Type", *kind);
    }
    let request = request.body(body.map(|b| b.1.clone()).unwrap_or_default()).map_err(|e| wrong(format!("The address or a header is not right: {e}")))?;
    let agent = ureq::Agent::new_with_config(config);
    let mut answer = agent.run(request).map_err(|e| Trouble { reason: format!("No answer: {e}"), passing: true })?;
    let status = answer.status();
    if status.is_success() {
        return Ok(());
    }
    let said = answer.body_mut().with_config().limit(4096).read_to_string().unwrap_or_default();
    let said: String = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let reason = if status.is_redirection() { "The address has moved; use the new one".to_owned() } else { format!("The service answered {status}. {said}").trim().to_owned() };
    Err(Trouble { reason, passing: status.is_server_error() || status.as_u16() == 429 })
}

/// The last of a file's first `length` bytes. The place at which the program writes next must not move, which it would
/// with a seek; Windows has no other way.
fn tail(file: &std::fs::File, length: u64) -> Vec<u8> {
    let mut last = vec![0; 4096];
    #[cfg(unix)]
    let read = std::os::unix::fs::FileExt::read_at(file, &mut last, length.saturating_sub(4096)).unwrap_or(0);
    #[cfg(not(unix))]
    let read = {
        let _ = (file, length);
        0
    };
    last.truncate(read);
    last
}

fn run(program: &std::path::Path, args: &[String], env: &[(String, String)], input: &str, longest: Duration) -> Result<(), Trouble> {
    let failed = |reason: String| Trouble { reason, passing: false };
    let mut all: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    let mut start = program;
    if cfg!(windows) && program.extension().is_some_and(|e| e.eq_ignore_ascii_case("ps1")) {
        all.splice(0..0, ["-NoProfile".into(), "-ExecutionPolicy".into(), "Bypass".into(), "-File".into(), program.into()]);
        start = "powershell".as_ref();
    }
    let mut command = crate::tools::prepare_command(start, &all);
    // Files and not pipes: when Mr. Ripper is closed, a program that is still at work must not lose them.
    let file = || tempfile::tempfile().map_err(|e| failed(format!("There is no room for temporary files: {e}")));
    let mut asked = file()?;
    asked.write_all(input.as_bytes()).and_then(|()| asked.rewind()).map_err(|e| failed(e.to_string()))?;
    let mut said = file()?;
    let stderr = said.try_clone().map_err(|e| failed(e.to_string()))?;
    command.envs(env.iter().map(|(k, v)| (k, v))).stdin(asked).stdout(Stdio::null()).stderr(stderr);
    // Ctrl+C is meant for Mr. Ripper.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(|error| {
        let hint = if error.kind() == std::io::ErrorKind::PermissionDenied && cfg!(unix) { ". Allow it to be run as a program: chmod +x" } else { "" };
        failed(format!("{} did not start: {error}{hint}", program.display()))
    })?;
    let began = Instant::now();
    // The end of what was thrown away: it may have been the last it had to say.
    let mut before = Vec::new();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if began.elapsed() > longest => {
                // With everything it started, or a script's own programs would go on. They are one group; see above.
                #[cfg(unix)]
                // SAFETY: the child was not waited for, so its number is still its own.
                unsafe {
                    libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
                }
                child.kill().ok();
                child.wait().ok();
                return Err(failed(format!("The program did not end within {} hours and was stopped", longest.as_secs() / 3600)));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => return Err(failed(error.to_string())),
        }
        // Only its last words matter; one that never stops talking must not fill the disk.
        if let Some(length) = said.metadata().ok().map(|about| about.len()).filter(|length| *length > MOST_SAID) {
            before = tail(&said, length);
            said.set_len(0).ok();
        }
    };
    if status.success() {
        return Ok(());
    }
    let mut last = before;
    let end = said.metadata().map_or(0, |about| about.len());
    said.seek(SeekFrom::Start(end.saturating_sub(4096))).and_then(|_| said.read_to_end(&mut last)).ok();
    // Where something was thrown away, the file is empty up to what came after.
    last.retain(|byte| *byte != 0);
    let last = String::from_utf8_lossy(&last).trim_matches(['\0', ' ', '\r', '\n', '\t']).lines().last().unwrap_or_default().to_owned();
    Err(failed(format!("The program ended with an error ({status}). {last}").trim().to_owned()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str, seconds: u64) -> Result<(), Trouble> {
        run("/bin/sh".as_ref(), &["-c".into(), script.into()], &[], "{}", Duration::from_secs(seconds))
    }

    #[test]
    fn a_script_that_hangs_is_stopped_with_all_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("mark");
        let reason = sh(&format!("(sleep 2; touch '{}') & sleep 60", mark.display()), 1).unwrap_err().reason;
        assert!(reason.contains("was stopped"), "{reason}");
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!mark.exists(), "a program of the script went on");
    }

    #[test]
    fn a_flood_of_words_is_cut_and_a_crash_is_told() {
        let reason = sh("head -c 60000000 /dev/zero | tr '\\0' x >&2; echo >&2; echo the end >&2; sleep 0.2; kill -SEGV $$", 30).unwrap_err().reason;
        assert!(reason.contains("signal") && reason.len() < 5000, "{reason}");
        assert!(reason.contains("the end"), "{reason}");
    }
}
