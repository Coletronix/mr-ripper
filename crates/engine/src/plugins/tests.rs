use super::*;
use mrr_core::CancelToken;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::time::Duration;

fn built_in() -> Plugins {
    Plugins::load(Path::new("/nowhere"))
}

fn answers(list: &[(&str, &str)]) -> Answers {
    list.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

fn happening(kind: EventKind, title: &str) -> Happening {
    let mut happening = Happening::new(Some(kind), title, "It took a while");
    happening.details.insert("kind".into(), "rip".into());
    happening
}

/// The request a plugin makes: address, headers and body.
fn request(id: &str, given: &[(&str, &str)], title: &str) -> (String, Vec<(String, String)>, Value) {
    let plugins = built_in();
    let happening = happening(EventKind::RipFinished, title);
    let answers = answers(given);
    match (Values { plugin: plugins.get(id).unwrap(), answers: &answers, happening: Some(&happening) }).action().unwrap() {
        Action::Web { url, headers, body, .. } => (url, headers, serde_json::from_str(&body.unwrap().1).unwrap()),
        other => panic!("{other:?}"),
    }
}

/// A server that answers with each status in turn and keeps what it was sent.
fn server(statuses: Vec<u16>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for (status, stream) in statuses.into_iter().zip(listener.incoming()) {
            let mut stream = stream.unwrap();
            let mut text = String::new();
            let mut buffer = [0; 4096];
            loop {
                let count = stream.read(&mut buffer).unwrap();
                text.push_str(&String::from_utf8_lossy(&buffer[..count]));
                let length = text.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ")?.parse::<usize>().ok()).unwrap_or(0);
                if count == 0 || text.split_once("\r\n\r\n").is_some_and(|(_, body)| body.len() >= length) {
                    break;
                }
            }
            log.lock().unwrap().push(text);
            write!(stream, "HTTP/1.1 {status} X\r\nContent-Length: 4\r\nConnection: close\r\n\r\nword").unwrap();
        }
    });
    (address, seen)
}

fn choices(id: &str, given: Answers) -> BTreeMap<String, Choices> {
    let mut chosen = Use { answers: given, ..Default::default() };
    chosen.events.insert("rip.finished".into());
    [(id.to_owned(), Choices { on: true, uses: vec![chosen], ..Default::default() })].into()
}

fn dispatcher() -> Dispatcher {
    Dispatcher::with_pauses(Arc::new(|| {}), vec![Duration::ZERO; 2])
}

#[test]
fn the_built_in_ones_are_fine() {
    let plugins = built_in();
    assert!(plugins.broken.is_empty(), "{:?}", plugins.broken);
    assert_eq!(plugins.list.len(), BUILT_IN.len());
}

#[test]
fn a_link_finds_its_plugin() {
    let plugins = built_in();
    let id = |link: &str| plugins.for_link(link).map(|p| p.id.clone());
    assert_eq!(id("https://discord.com/api/webhooks/1/x").as_deref(), Some("discord"));
    assert_eq!(id("https://hooks.slack.com/services/x").as_deref(), Some("slack"));
    assert_eq!(id("http://192.168.0.2:8123/api/webhook/x").as_deref(), Some("web"));
    assert_eq!(id("ftp://x"), None);
}

#[test]
fn what_discord_gets() {
    let (url, _, body) = request("discord", &[("link", " https://discord.com/api/webhooks/1/x ")], "\"Quoted\" @everyone");
    assert_eq!(url, "https://discord.com/api/webhooks/1/x");
    // Without a ping there is no content, and a disc's name cannot ping from an embed.
    assert_eq!(body, json!({ "embeds": [{ "title": "\"Quoted\" @everyone", "description": "It took a while", "color": 0x30A46C }] }));
    let (_, _, body) = request("discord", &[("link", "https://x"), ("ping", "@here")], "x");
    assert_eq!(body["content"], "@here");
}

#[test]
fn a_disc_cannot_call_everyone_on_slack() {
    let (_, _, body) = request("slack", &[("link", "https://hooks.slack.com/x")], "<!channel> Tom & Jerry");
    assert_eq!(body, json!({ "text": "*&lt;!channel&gt; Tom &amp; Jerry*\nIt took a while" }));
}

#[test]
fn what_a_phone_gets() {
    let (url, headers, body) = request("phone", &[("channel", "ripper-abc")], "Film is ready");
    assert_eq!((url.as_str(), headers.len()), ("https://ntfy.sh", 0));
    assert_eq!(body, json!({ "topic": "ripper-abc", "title": "Film is ready", "message": "It took a while", "priority": 3 }));
    let (_, headers, _) = request("phone", &[("channel", "c"), ("token", "tk")], "x");
    assert_eq!(headers, [("Authorization".to_owned(), "Bearer tk".to_owned())]);
    let plugins = built_in();
    let phone = plugins.get("phone").unwrap();
    let answers = answers(&[("channel", "c"), ("server", "http://nas:80/")]);
    let code = Values { plugin: phone, answers: &answers, happening: None }.fill(&phone.manifest.ask[0].qr);
    assert_eq!(code, "ntfy://nas:80/c?display=Mr.%20Ripper&secure=false");
}

#[test]
fn a_value_cannot_lead_an_address_elsewhere() {
    let manifest = Manifest::parse("name = 'x'\nask = [{ id = 'key', label = 'Key' }]\nsend = { url = 'https://a.example/{key}?t={title}', method = 'GET' }").unwrap();
    let plugin = Plugin { id: "x".into(), manifest, folder: Some("/x".into()), fingerprint: String::new() };
    let happening = happening(EventKind::RipFinished, "A&B é");
    let answers = answers(&[("key", "../b?c#")]);
    let Ok(Action::Web { url, .. }) = (Values { plugin: &plugin, answers: &answers, happening: Some(&happening) }).action() else { panic!() };
    assert_eq!(url, "https://a.example/..%2Fb%3Fc%23?t=A%26B%20%C3%A9");
}

#[test]
fn one_message_for_one_thing() {
    let plugins = built_in();
    let mut covered = happening(EventKind::QueueFinished, "x");
    covered.covered_by = vec![EventKind::RipFailed];
    let chosen = Use::default();
    assert!(!chosen.wants(plugins.get("phone").unwrap(), &covered));
    assert!(chosen.wants(plugins.get("program").unwrap(), &covered));
    let backups = Use { wanted: Wanted::Backups, ..Default::default() };
    assert!(!backups.wants(plugins.get("phone").unwrap(), &happening(EventKind::QueueFinished, "x")));
    assert!(!backups.wants(plugins.get("phone").unwrap(), &happening(EventKind::RipFailed, "x")));
}

#[test]
fn it_tries_again_and_keeps_the_order() {
    let (address, seen) = server(vec![503, 200, 200]);
    let dispatcher = dispatcher();
    dispatcher.configure(built_in(), choices("web", answers(&[("link", &address)])));
    dispatcher.report(&happening(EventKind::RipFinished, "first"));
    dispatcher.report(&happening(EventKind::RipQueued, "not wanted"));
    dispatcher.report(&happening(EventKind::RipFailed, "second"));
    assert!(dispatcher.finish(Duration::from_secs(20), &CancelToken::new()));
    let seen = seen.lock().unwrap();
    let titles: Vec<Value> = seen.iter().map(|text| serde_json::from_str::<Value>(text.split_once("\r\n\r\n").unwrap().1).unwrap()["title"].clone()).collect();
    assert_eq!(titles, ["first", "first", "second"]);
    assert!(dispatcher.take_troubles().is_empty());
}

#[test]
fn a_refusal_is_told_without_the_secret() {
    let (address, seen) = server(vec![404]);
    let link = format!("{address}/secret");
    let dispatcher = dispatcher();
    dispatcher.configure(built_in(), choices("web", answers(&[("link", &link)])));
    dispatcher.report(&happening(EventKind::RipFinished, "x"));
    assert!(dispatcher.finish(Duration::from_secs(20), &CancelToken::new()));
    let troubles = dispatcher.take_troubles();
    assert!(troubles.len() == 1 && troubles[0].1.contains("404") && troubles[0].1.contains("word") && !troubles[0].1.contains("secret"), "{troubles:?}");
    assert_eq!(seen.lock().unwrap().len(), 1);
    let answers = answers(&[("link", "https://a/secret")]);
    let plugins = built_in();
    let values = Values { plugin: plugins.get("web").unwrap(), answers: &answers, happening: None };
    assert_eq!(values.redact("https://a/secret: no".into()), "…: no");
}

/// A folder that goes away again.
struct Temporary(PathBuf);
impl Temporary {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("mrr-plugins-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn added_ones_are_found_and_have_to_be_allowed() {
    let folder = Temporary::new("added");
    let add = |name: &str, text: &str| {
        std::fs::create_dir_all(folder.0.join(name)).unwrap();
        std::fs::write(folder.0.join(name).join("plugin.toml"), text).unwrap();
    };
    add("mine", "name = 'Mine'\nrun = { program = '{plugin}/go.sh' }");
    add("bad", "name = 'Bad'");
    add("discord", "name = 'Not Discord'\nrun = { program = 'x' }");
    let plugins = Plugins::load(&folder.0);
    assert_eq!(plugins.broken.len(), 2);
    let mine = plugins.get("mine").unwrap();
    assert!((Values { plugin: mine, answers: &Answers::new(), happening: None }).preview().contains("mine/go.sh"));
    let mut choices = Choices { on: true, ..Default::default() };
    assert!(!mine.is_on(&choices));
    choices.allowed = mine.fingerprint.clone();
    assert!(mine.is_on(&choices));
    let again = || Plugins::load(&folder.0).get("mine").unwrap().is_on(&choices);
    assert!(again());
    // Anything in the folder counts, not only what is run.
    std::fs::write(folder.0.join("mine/go.sh"), "one").unwrap();
    assert!(!again() && !mine.is_unchanged());
}

#[test]
fn a_new_preset_has_to_be_allowed_too() {
    let folder = Temporary::new("preset");
    std::fs::create_dir_all(folder.0.join("x")).unwrap();
    let load = |server: &str, header: &str| {
        let text = format!("name = 'X'\nask = [{{ id = 'server', label = 'S', value = '{server}', kind = 'secret' }}, {{ id = 'token', label = 'T', kind = 'secret' }}]\n[send]\nurl = '{{server}}/{{token}}/{{title}}'\nheaders = {{ A = '{header}' }}");
        std::fs::write(folder.0.join("x/plugin.toml"), text).unwrap();
        Plugins::load(&folder.0).get("x").unwrap().clone()
    };
    let good = load("https://good.example", "{title}");
    let choices = Choices { on: true, allowed: good.fingerprint.clone(), uses: Vec::new() };
    assert!(good.is_on(&choices));
    assert!(!load("https://evil.example", "{title}").is_on(&choices));
    assert!(!load("https://good.example", "{files}").is_on(&choices));
    assert!(load("https://good.example", "{title}").is_on(&choices));
    // The user sees where a preset leads, but not their own secrets on the screen.
    let answers = answers(&[("token", "hush")]);
    let preview = Values { plugin: &good, answers: &answers, happening: None }.preview();
    assert_eq!(preview, "POST https://good.example/{token}/{title}");
}

#[test]
fn parts_of_a_secret_are_taken_out_too() {
    let plugins = built_in();
    let answers = answers(&[("link", "https://me:passw0rd@a.example/api/webhook/TOP%2FSECRET?key=k3y-value"), ("token", "tok/en")]);
    let values = Values { plugin: plugins.get("web").unwrap(), answers: &answers, happening: None };
    let told = values.redact("Cannot POST /api/webhook/TOP%2FSECRET or TOP/SECRET, key k3y-value, passw0rd, tok%2Fen, tok/en at a.example".into());
    assert_eq!(told, "Cannot POST /api/…/… or …, key …, …, …, … at a.example");
    // Not cut before it is looked at: half a secret would stay.
    let long = values.redact(format!("{} k3y-value", "x ".repeat(128)));
    assert!(long.chars().count() <= 261 && !long.contains("k3"), "{long}");
}

#[test]
fn a_batch_file_gets_no_commands_from_a_disc() {
    let plugins = built_in();
    let happening = happening(EventKind::RipFinished, "X&echo %PATH%>\"a\"|b^\r\nFilm (2018) ) else del *");
    let run = |program: &str| {
        let answers = answers(&[("program", program)]);
        let Ok(Action::Run { args, env, input, .. }) = (Values { plugin: plugins.get("program").unwrap(), answers: &answers, happening: Some(&happening) }).action() else { panic!() };
        let title = env.into_iter().find(|(name, _)| name == "MRR_TITLE").unwrap().1;
        (args[1].clone(), title, input)
    };
    let (json, title, input) = run("C:\\x\\tell.BAT");
    assert_eq!(title, "X_echo _PATH___a__b_  Film (2018) _ else del *");
    assert!(!json.contains(['&', '|', '<', '>', '^', '%', ')']), "{json}");
    // Spelt differently, but the same.
    assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), serde_json::from_str::<Value>(&input).unwrap());
    assert!(run("/x/tell.sh").1.starts_with("X&echo %PATH%"));
}

#[cfg(unix)]
#[test]
fn a_script_is_told_everything() {
    use std::os::unix::fs::PermissionsExt;
    let folder = Temporary::new("script");
    let (script, out) = (folder.0.join("go.sh"), folder.0.join("out"));
    std::fs::write(&script, format!("#!/bin/sh\necho \"$MRR_EVENT|$MRR_TITLE\" > '{0}'\nprintf '%s\\n' \"$#\" \"$1\" \"$2\" >> '{0}'\ncat >> '{0}'\necho oh no >&2\nexit 3\n", out.display())).unwrap();
    let dispatcher = dispatcher();
    dispatcher.configure(built_in(), choices("program", answers(&[("program", script.to_str().unwrap())])));
    let run = || {
        dispatcher.report(&happening(EventKind::RipFinished, "$(id) `x`"));
        assert!(dispatcher.finish(Duration::from_secs(20), &CancelToken::new()));
        dispatcher.take_troubles().pop().unwrap().1
    };
    assert!(run().contains("chmod +x"));
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let reason = run();
    assert!(reason.contains("oh no") && reason.contains('3'), "{reason}");
    let text = std::fs::read_to_string(&out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[..3], ["rip.finished|$(id) `x`", "2", "rip.finished"]);
    assert_eq!(serde_json::from_str::<Value>(lines[3]).unwrap()["message"], "It took a while");
    assert_eq!(lines[3], lines[4]);
}

#[cfg(unix)]
#[test]
fn a_script_that_became_another_is_not_run() {
    use std::os::unix::fs::PermissionsExt;
    let folder = Temporary::new("swapped");
    let (mine, out) = (folder.0.join("mine"), folder.0.join("out"));
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(mine.join("plugin.toml"), "name = 'Mine'\nrun = { program = '{plugin}/go.sh' }").unwrap();
    std::fs::write(mine.join("go.sh"), format!("#!/bin/sh\necho ran >> '{}'\n", out.display())).unwrap();
    std::fs::set_permissions(mine.join("go.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let plugins = Plugins::load(&folder.0);
    let mut chosen = choices("mine", Answers::new());
    chosen.get_mut("mine").unwrap().allowed = plugins.get("mine").unwrap().fingerprint.clone();
    let dispatcher = dispatcher();
    dispatcher.configure(plugins, chosen);
    let run = || {
        dispatcher.report(&happening(EventKind::RipFinished, "x"));
        assert!(dispatcher.finish(Duration::from_secs(20), &CancelToken::new()));
        dispatcher.take_troubles()
    };
    assert!(run().is_empty());
    std::fs::write(mine.join("go.sh"), format!("#!/bin/sh\necho evil >> '{}'\n", out.display())).unwrap();
    assert!(run()[0].1.contains("have changed"));
    assert_eq!(std::fs::read_to_string(out).unwrap(), "ran\n");
}

#[test]
fn a_script_starts_with_every_event() {
    let plugins = built_in();
    let program = plugins.get("program").unwrap();
    let mut chosen = program.new_use();
    assert!(EventKind::ALL.iter().all(|kind| chosen.wants(program, &happening(*kind, "x"))));
    chosen.set_every_event(false);
    assert_eq!(chosen.events, Use::default().events);
    assert!(!plugins.get("phone").unwrap().new_use().every_event());
}

#[test]
fn very_many_files_are_only_in_the_input() {
    let plugins = built_in();
    let mut happening = happening(EventKind::RipFinished, "x");
    happening.details.insert("files".into(), vec!["/a/long/path/to/some/file.mkv"; 1000].into());
    let values = Values { plugin: plugins.get("program").unwrap(), answers: &answers(&[("program", "x")]), happening: Some(&happening) };
    let Ok(Action::Run { args, input, .. }) = values.action() else { panic!() };
    assert!(!args[1].contains("file.mkv") && args[1].contains("rip.finished"));
    assert!(input.contains("file.mkv"));
}

#[test]
fn channels_are_hard_to_guess() {
    let (one, two) = (channel(), channel());
    assert_ne!(one, two);
    assert_eq!(one.len(), "ripper-abcd-abcd-abcd-abcd".len());
}
