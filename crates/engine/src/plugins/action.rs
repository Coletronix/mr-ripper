//! Fills in a plugin's templates and carries out the one thing it does.
use super::manifest::{AskKind, Part, parts};
use super::{Answers, Plugin};
use crate::events::Happening;
use serde_json::Value;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The most a list of files may add to a program's arguments: a Windows batch file takes 8191 characters in all.
const LONGEST_DETAILS: usize = 6000;

/// A script may copy a film to a slow place, but one that hangs must end some day.
const LONGEST_RUN: Duration = Duration::from_secs(12 * 3600);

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
        let env = details.iter().map(|(name, value)| (format!("MRR_{}", name.to_uppercase()), plain(value, "\n").replace('\0', ""))).filter(|(_, value)| value.len() < 30_000);
        let input = Value::Object(details.clone()).to_string();
        let mut short = self.happening.cloned();
        if let Some(happening) = short.as_mut().filter(|_| input.len() > LONGEST_DETAILS) {
            happening.details.remove("files");
        }
        let short = Values { happening: short.as_ref(), ..*self };
        Ok(Action::Run {
            program: self.fill(&run.program).into(),
            args: run.args.iter().map(|arg| short.fill(arg).replace('\0', "")).collect(),
            env: env.collect(),
            input,
        })
    }

    /// Takes the user's secrets out of an error message.
    pub fn redact(&self, mut text: String) -> String {
        for ask in self.plugin.manifest.ask.iter().filter(|ask| matches!(ask.kind, AskKind::Secret | AskKind::Channel)) {
            let answer = self.answer(&ask.id);
            if !answer.is_empty() {
                text = text.replace(&answer, "…");
            }
        }
        text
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

impl Action {
    /// Does it, and waits until it is done.
    pub fn perform(&self) -> Result<(), Trouble> {
        match self {
            Self::Web { method, url, headers, body } => web(method, url, headers, body.as_ref()),
            Self::Run { program, args, env, input } => run(program, args, env, input),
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
    let said: String = said.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
    let reason = if status.is_redirection() { "The address has moved; use the new one".to_owned() } else { format!("The service answered {status}. {said}").trim().to_owned() };
    Err(Trouble { reason, passing: status.is_server_error() || status.as_u16() == 429 })
}

fn run(program: &std::path::Path, args: &[String], env: &[(String, String)], input: &str) -> Result<(), Trouble> {
    let failed = |reason: String| Trouble { reason, passing: false };
    let mut all: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    let mut start = program;
    if cfg!(windows) && program.extension().is_some_and(|e| e.eq_ignore_ascii_case("ps1")) {
        all.splice(0..0, ["-NoProfile".into(), "-ExecutionPolicy".into(), "Bypass".into(), "-File".into(), program.into()]);
        start = "powershell".as_ref();
    }
    let mut command = crate::tools::prepare_command(start, &all);
    command.envs(env.iter().map(|(k, v)| (k, v))).stdin(Stdio::piped()).stdout(Stdio::null());
    let mut child = command.spawn().map_err(|error| {
        let hint = if error.kind() == std::io::ErrorKind::PermissionDenied && cfg!(unix) { ". Allow it to be run as a program: chmod +x" } else { "" };
        failed(format!("{} did not start: {error}{hint}", program.display()))
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_owned();
        // A program that does not care for it closes this early.
        std::thread::spawn(move || stdin.write_all(input.as_bytes()).ok());
    }
    let said = Arc::new(Mutex::new(Vec::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let said = said.clone();
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = stderr.read(&mut buffer) {
                let mut said = said.lock().unwrap_or_else(|e| e.into_inner());
                said.extend_from_slice(&buffer[..count]);
                let extra = said.len().saturating_sub(4096);
                said.drain(..extra);
            }
        });
    }
    let began = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if began.elapsed() > LONGEST_RUN => {
                child.kill().ok();
                child.wait().ok();
                return Err(failed("The program did not end within 12 hours and was stopped".into()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => return Err(failed(error.to_string())),
        }
    };
    if status.success() {
        return Ok(());
    }
    // Its last words may still be on their way.
    std::thread::sleep(Duration::from_millis(50));
    let said = String::from_utf8_lossy(&said.lock().unwrap_or_else(|e| e.into_inner())).trim().lines().last().unwrap_or_default().to_owned();
    Err(failed(format!("The program ended with an error ({status}). {said}").trim().to_owned()))
}
