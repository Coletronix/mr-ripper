//! A plugin's description file, `plugin.toml`: what it asks the user for and what it does with that. There is no code in
//! it; docs/plugins.md explains the format.
use crate::events::DETAILS;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskKind {
    #[default]
    Text,
    /// Hidden while it is not looked at.
    Secret,
    File,
    /// A name nobody can guess, made up for the user.
    Channel,
    Switch,
    Choice,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

/// One field of the plugin's page.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub kind: AskKind,
    /// What it is until the user changes it.
    #[serde(default)]
    pub value: String,
    /// Shown in the empty field.
    #[serde(default)]
    pub hint: String,
    /// Shown under the field.
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub optional: bool,
    /// Kept out of sight under "More settings".
    #[serde(default)]
    pub more: bool,
    #[serde(default)]
    pub options: Vec<Choice>,
    /// Shown as a code to scan.
    #[serde(default)]
    pub qr: String,
}

fn post() -> String {
    "POST".into()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Send {
    pub url: String,
    #[serde(default = "post")]
    pub method: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub json: Option<Value>,
    pub text: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}

fn puzzle() -> String {
    "puzzle-piece".into()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    #[serde(default)]
    pub about: String,
    #[serde(default = "puzzle")]
    pub icon: String,
    /// The oldest Mr. Ripper it works with.
    #[serde(default)]
    pub needs: String,
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub website: String,
    /// A pasted link that begins with one of these belongs to this plugin, and goes into its first field.
    #[serde(default)]
    pub matches: Vec<String>,
    #[serde(default)]
    pub ask: Vec<Ask>,
    /// Starts out with every event instead of the most important ones.
    #[serde(default)]
    pub every_event: bool,
    pub send: Option<Send>,
    pub run: Option<Run>,
}

/// What a file must at least say to find out whether it is meant for a newer Mr. Ripper.
#[derive(Deserialize)]
struct Needs {
    #[serde(default)]
    needs: String,
}

fn version(text: &str) -> Option<Vec<u32>> {
    text.split('.').map(|n| n.parse().ok()).collect()
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        // Asked first: a file for a newer version may have things in it that this one does not know.
        if let Ok(Needs { needs }) = toml::from_str(text)
            && !needs.is_empty()
        {
            let wanted = version(&needs).ok_or(format!("needs = \"{needs}\" is not a version"))?;
            if Some(wanted) > version(env!("CARGO_PKG_VERSION")) {
                return Err(format!("It needs Mr. Ripper {needs} or newer"));
            }
        }
        let manifest: Self = toml::from_str(text).map_err(|e| e.to_string().trim().to_owned())?;
        manifest.check()?;
        Ok(manifest)
    }

    fn check(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("It has no name".into());
        }
        for (index, ask) in self.ask.iter().enumerate() {
            let id = &ask.id;
            if id.is_empty() || !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
                return Err(format!("The field id “{id}” may only have small letters, digits and _"));
            }
            if RESERVED.contains(&id.as_str()) || DETAILS.iter().any(|(name, _)| name == id) || self.ask[..index].iter().any(|other| other.id == *id) {
                return Err(format!("The field id “{id}” is taken"));
            }
            if (ask.kind == AskKind::Choice) == ask.options.is_empty() {
                return Err(format!("“{id}” needs options if it is a choice, and only then"));
            }
            self.known(&ask.qr)?;
        }
        match (&self.send, &self.run) {
            (Some(send), None) => {
                if !["GET", "POST", "PUT", "PATCH"].contains(&send.method.as_str()) {
                    return Err(format!("{} is not a method it can send with", send.method));
                }
                if send.json.is_some() && send.text.is_some() {
                    return Err("It sends either json or text, not both".into());
                }
                self.known(&send.url)?;
                send.headers.values().chain(&send.text).try_for_each(|text| self.known(text))?;
                send.json.as_ref().map_or(Ok(()), |json| self.known_in(json))
            }
            (None, Some(run)) => {
                self.known(&run.program)?;
                run.args.iter().try_for_each(|text| self.known(text))
            }
            _ => Err("It needs one of [send] and [run]".into()),
        }
    }

    fn known(&self, text: &str) -> Result<(), String> {
        for part in parts(text) {
            if let Part::Name { name, .. } = part
                && !RESERVED.contains(&name)
                && !DETAILS.iter().any(|(detail, _)| *detail == name)
                && !self.ask.iter().any(|ask| ask.id == name)
            {
                return Err(format!("{{{name}}} is neither a field nor a detail"));
            }
        }
        Ok(())
    }

    fn known_in(&self, json: &Value) -> Result<(), String> {
        match json {
            Value::String(text) => self.known(text),
            Value::Array(items) => items.iter().try_for_each(|item| self.known_in(item)),
            Value::Object(map) => map.values().try_for_each(|item| self.known_in(item)),
            _ => Ok(()),
        }
    }

    /// Where it sends to or what it runs, as the file has it. The user agrees to exactly this.
    pub fn action(&self) -> String {
        match (&self.send, &self.run) {
            (Some(send), _) => format!("{} {}", send.method, send.url),
            (_, Some(run)) => std::iter::once(&run.program).chain(&run.args).cloned().collect::<Vec<_>>().join(" "),
            _ => String::new(),
        }
    }
}

/// All details at once, and the plugin's own folder.
const RESERVED: [&str; 2] = ["details", "plugin"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part<'a> {
    Text(&'a str),
    /// `{name}` or `{name:filter}`.
    Name { name: &'a str, filter: &'a str },
}

/// Splits a text at its `{names}`. Braces round anything else are just braces.
pub fn parts(text: &str) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    let (mut from, mut at) = (0, 0);
    while let Some(open) = text[at..].find('{').map(|i| i + at) {
        at = open + 1;
        let Some(close) = text[at..].find('}').map(|i| i + at) else { break };
        let (name, filter) = text[at..close].split_once(':').unwrap_or((&text[at..close], ""));
        let word = !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if word && ["", "host", "secure"].contains(&filter) {
            if from < open {
                parts.push(Part::Text(&text[from..open]));
            }
            parts.push(Part::Name { name, filter });
            (from, at) = (close + 1, close + 1);
        }
    }
    if from < text.len() {
        parts.push(Part::Text(&text[from..]));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_braces() {
        let name = |name| Part::Name { name, filter: "" };
        assert_eq!(parts("a {title}{year}"), [Part::Text("a "), name("title"), name("year")]);
        assert_eq!(parts(r#"{"a": {file}}"#), [Part::Text(r#"{"a": "#), name("file"), Part::Text("}")]);
        assert_eq!(parts("{server:host}/é{"), [Part::Name { name: "server", filter: "host" }, Part::Text("/é{")]);
        assert!(parts("").is_empty());
    }

    #[test]
    fn mistakes_are_explained() {
        let error = |text: &str| Manifest::parse(text).unwrap_err();
        assert!(error("name = 'x'").contains("[send] and [run]"));
        assert!(error("name = 'x'\nsend = { url = '{link}' }").contains("{link}"));
        assert!(error("name = 'x'\nneeds = '99.0.0'\nnew_thing = 1").contains("99.0.0"));
        assert!(error("name = 'x'\nnew_thing = 1").contains("new_thing"));
        assert!(error("name = 'x'\nask = [{ id = 'title', label = 'T' }]\nrun = { program = 'x' }").contains("taken"));
        assert!(Manifest::parse("name = 'x'\nneeds = '0.1.0'\nrun = { program = '{plugin}/go.sh', args = ['{title}'] }").is_ok());
    }
}
