//! How agents look: label, icon and color per agent, the built-in ones and
//! those of the settings file ([docs/usage.md], "Agent looks").
//!
//! The file is a JSON list like `[{"id": "claude-team", "kind": "claude",
//! "label": "Claude Team", "icon": "U+EC82", "color": "#af87ff"}]`.

use crate::ctx::env;
use serde::{Deserialize, Serialize, Serializer};
use std::path::PathBuf;
use std::sync::LazyLock;
use unicode_width::UnicodeWidthStr;

type Rgb = (u8, u8, u8);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Look {
    pub id: String,
    /// The agent family: `claude` for `claude-team`.
    pub kind: String,
    pub label: String,
    /// A Nerd Font glyph, or empty.
    pub icon: String,
    #[serde(serialize_with = "hex")]
    pub color: Option<Rgb>,
}

/// An entry of the settings file.
#[derive(Deserialize)]
struct Entry {
    id: String,
    kind: Option<String>,
    label: Option<String>,
    icon: Option<String>,
    color: Option<String>,
}

fn hex<S: Serializer>(color: &Option<Rgb>, serializer: S) -> Result<S::Ok, S::Error> {
    match color {
        Some((r, g, b)) => serializer.serialize_str(&format!("#{r:02x}{g:02x}{b:02x}")),
        None => serializer.serialize_none(),
    }
}

fn parse_color(text: &str) -> Option<Rgb> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let part = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some((part(0)?, part(2)?, part(4)?))
}

/// A glyph, or its code point as `U+EC82`. Nothing that could move the cursor
/// or take more than two columns.
fn parse_icon(text: &str) -> Option<String> {
    let icon = match text.strip_prefix("U+").or_else(|| text.strip_prefix("u+")) {
        Some(code) => char::from_u32(u32::from_str_radix(code, 16).ok()?)?.to_string(),
        None => text.to_owned(),
    };
    (!icon.contains(|c: char| c.is_control() || c.is_whitespace())
        && icon.chars().count() <= 2
        && (1..=2).contains(&icon.width()))
    .then_some(icon)
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

fn valid_label(label: &str) -> bool {
    // Control characters, and those that turn the direction of the text
    static HIDDEN: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\p{C}").expect("valid class"));
    !label.trim().is_empty() && label.chars().count() <= 64 && !HIDDEN.is_match(label)
}

#[derive(Debug, Default)]
pub struct Looks(Vec<Look>);

impl Looks {
    fn builtin() -> Looks {
        let look = |id: &str, kind: &str, label: &str, icon: &str, color| Look {
            id: id.into(),
            kind: kind.into(),
            label: label.into(),
            icon: icon.into(),
            color,
        };
        let circus = "\u{f0508}";
        let nix = Some((126, 186, 228));
        Looks(vec![
            look(
                "claude",
                "claude",
                "Claude",
                "\u{ec82}",
                Some((217, 119, 87)),
            ),
            look("codex", "codex", "Codex", "\u{ec81}", Some((72, 205, 185))),
            look(
                "agy",
                "agy",
                "Antigravity",
                "\u{f02ad}",
                Some((139, 181, 255)),
            ),
            look(
                "opencode",
                "opencode",
                "OpenCode",
                "\u{f06a9}",
                Some((226, 232, 240)),
            ),
            look("gemini", "gemini", "Gemini", "\u{ec10}", None),
            look("copilot", "copilot", "Copilot", "\u{ec1e}", None),
            look("shell", "shell", "Shell", "\u{ea85}", None),
            look("nixbot", "nixbot", "nixbot", "\u{f313}", nix),
            look("nix build", "nixbot", "nix build", "\u{f313}", nix),
            look("circus", "circus", "Circus", circus, None),
            look(
                "browser-daemon",
                "browser-daemon",
                "browser-daemon",
                "\u{f02a0}",
                None,
            ),
        ])
    }

    /// The built-in looks with the entries of the settings on top; and what is
    /// wrong with those that were left out.
    fn with(text: &str) -> (Looks, Vec<String>) {
        let mut looks = Looks::builtin();
        let mut problems = Vec::new();
        let entries: Vec<serde_json::Value> = match serde_json::from_str(text) {
            Ok(entries) => entries,
            Err(error) => return (looks, vec![error.to_string()]),
        };
        for (at, entry) in entries.into_iter().enumerate() {
            let entry: Entry = match serde_json::from_value(entry) {
                Ok(entry) => entry,
                Err(error) => {
                    problems.push(format!("entry {}: {error}", at + 1));
                    continue;
                }
            };
            if !valid_id(&entry.id) || !entry.kind.as_deref().is_none_or(valid_id) {
                problems.push(format!(
                    "entry {}: id and kind are lower-case letters, digits, dots, dashes and underscores",
                    at + 1
                ));
                continue;
            }
            let base = entry
                .kind
                .as_deref()
                .and_then(|kind| looks.find(kind))
                .or_else(|| looks.find(&entry.id));
            let mut look = Look {
                kind: entry
                    .kind
                    .or_else(|| base.map(|b| b.kind.clone()))
                    .unwrap_or_else(|| entry.id.clone()),
                label: base
                    .filter(|b| b.id == entry.id)
                    .map_or_else(|| entry.id.clone(), |b| b.label.clone()),
                icon: base.map(|b| b.icon.clone()).unwrap_or_default(),
                color: base.and_then(|b| b.color),
                id: entry.id,
            };
            let mut bad = |field: &str, what: &str| {
                problems.push(format!("{}: {field} is not {what}", look.id));
            };
            match entry.label {
                Some(label) if valid_label(&label) => look.label = label,
                Some(_) => bad("label", "a short text"),
                None => {}
            }
            match entry.icon.as_deref().map(parse_icon) {
                Some(Some(icon)) => look.icon = icon,
                Some(None) => bad("icon", "one glyph or U+XXXX"),
                None => {}
            }
            match entry.color.as_deref().map(parse_color) {
                Some(Some(color)) => look.color = Some(color),
                Some(None) => bad("color", "#rrggbb"),
                None => {}
            }
            looks.0.retain(|known| known.id != look.id);
            looks.0.push(look);
        }
        (looks, problems)
    }

    /// The look of an agent by its recorded name: its own, else that of the
    /// agent it is a variant of (`claude` for `claude-team`).
    pub fn find(&self, agent: &str) -> Option<&Look> {
        let name = agent.to_lowercase();
        let name = match name.as_str() {
            "claude-code" => "claude",
            "antigravity" => "agy",
            other => other,
        };
        self.0.iter().find(|look| look.id == name).or_else(|| {
            self.0
                .iter()
                .filter(|look| {
                    name.strip_prefix(look.id.as_str())
                        .is_some_and(|rest| rest.starts_with('-'))
                })
                .max_by_key(|look| look.id.len())
        })
    }

    pub fn glyph(&self, agent: &str) -> &str {
        self.find(agent).map_or("", |look| &look.icon)
    }

    /// Color the glyphs that stand before their agent's name.
    pub fn paint(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            let hit = self
                .0
                .iter()
                .filter(|look| !look.icon.is_empty())
                .find_map(|known| {
                    let name = rest.strip_prefix(known.icon.as_str())?.strip_prefix(' ')?;
                    let look = if name.starts_with("nix build") {
                        self.find("nix build")?
                    } else {
                        let end = |c: char| c.is_whitespace() || c == '\x1b';
                        self.find(name.split(end).next()?)?
                    };
                    (look.icon == known.icon).then_some(look)
                });
            match hit {
                Some(look) => {
                    match look.color {
                        Some((r, g, b)) => {
                            out += &format!("\x1b[38;2;{r};{g};{b}m{}\x1b[0m", look.icon)
                        }
                        None => out += &look.icon,
                    }
                    rest = &rest[look.icon.len()..];
                }
                None => {
                    out.push(c);
                    rest = &rest[c.len_utf8()..];
                }
            }
        }
        out
    }

    /// zsh `complist` patterns that color the glyphs of completed agents.
    /// complist counts UTF-8 bytes, so each captures as many characters after
    /// its glyph as the glyph has bytes beyond the first.
    pub fn complist(&self) -> Vec<String> {
        let mut looks: Vec<&Look> = self.0.iter().filter(|look| valid_id(&look.id)).collect();
        // The first that matches wins
        looks.sort_by_key(|look| std::cmp::Reverse(look.id.len()));
        looks
            .into_iter()
            .filter_map(|look| {
                let (r, g, b) = look.color?;
                let extra = look.icon.len().checked_sub(look.icon.chars().count() + 1)?;
                let (inside, after) = look.id.split_at_checked(extra)?;
                let icon = &look.icon;
                Some(format!("=(#b)({icon} {inside}){after}*=0=38;2;{r};{g};{b}"))
            })
            .collect()
    }

    pub fn list(&self) -> &[Look] {
        &self.0
    }
}

/// `RWORKER_AGENT_LOOKS=0`: agents are plain names, without icons and colors.
fn enabled() -> bool {
    env("RWORKER_AGENT_LOOKS") != "0"
}

fn file() -> Option<PathBuf> {
    let named = env("RWORKER_AGENTS_FILE");
    if !named.is_empty() {
        return Some(named.into());
    }
    let config = match env("XDG_CONFIG_HOME") {
        dir if dir.is_empty() => PathBuf::from(env("HOME")).join(".config"),
        dir => dir.into(),
    };
    [config, "/etc".into()]
        .into_iter()
        .map(|dir| dir.join("rworker/agents.json"))
        .find(|path| path.is_file())
}

static LOOKS: LazyLock<Looks> = LazyLock::new(|| {
    if !enabled() {
        return Looks::default();
    }
    let Some(path) = file() else {
        return Looks::builtin();
    };
    let (looks, problems) = match std::fs::read_to_string(&path) {
        Ok(text) => Looks::with(&text),
        Err(error) => (Looks::builtin(), vec![error.to_string()]),
    };
    for problem in problems {
        eprintln!(
            "{}: {}",
            path.display(),
            problem.replace(char::is_control, " ")
        );
    }
    looks
});

/// The looks of this process, read once.
pub fn looks() -> &'static Looks {
    &LOOKS
}

/// Which variant of `agent` runs with this configuration directory:
/// `claude-team` for a Claude in `~/.config/claude-team` or `~/.claude-team`.
pub fn variant(agent: &str, config_dir: &str) -> Option<String> {
    let name = config_dir.trim_end_matches('/').rsplit('/').next()?;
    let name = name.trim_start_matches('.').to_lowercase();
    let rest = name.strip_prefix(agent)?.strip_prefix('-')?;
    (!rest.is_empty() && valid_id(&name)).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEAM: &str = r##"[
        {"id": "claude-team", "kind": "claude", "label": "Claude Team", "color": "#AF87ff"},
        {"id": "codex", "color": "#010203"},
        {"id": "helper", "label": "Helper", "icon": "U+F0AD"}
    ]"##;

    #[test]
    fn settings_go_on_top_of_the_built_in_looks() {
        let (looks, problems) = Looks::with(TEAM);
        assert!(problems.is_empty(), "{problems:?}");
        let team = looks.find("claude-team").unwrap();
        assert_eq!(team.label, "Claude Team");
        assert_eq!(team.color, Some((175, 135, 255)));
        assert_eq!(team.icon, looks.glyph("claude"));
        let codex = looks.find("codex").unwrap();
        assert_eq!(
            (codex.label.as_str(), codex.color),
            ("Codex", Some((1, 2, 3)))
        );
        assert_eq!(looks.glyph("helper"), "\u{f0ad}");
        assert_eq!(looks.find("helper").unwrap().kind, "helper");
    }

    #[test]
    fn a_variant_without_settings_looks_like_its_agent() {
        let looks = Looks::builtin();
        assert_eq!(looks.find("claude-team").unwrap().id, "claude");
        assert_eq!(looks.find("claude-code").unwrap().id, "claude");
        assert_eq!(looks.glyph("antigravity"), looks.glyph("agy"));
        assert_eq!(looks.glyph("circus-qemu"), "\u{f0508}");
        assert!(looks.find("claudette").is_none());
        assert_eq!(looks.glyph("something"), "");
    }

    #[test]
    fn bad_values_are_left_out() {
        let (looks, problems) = Looks::with(
            r##"[
                {"id": "claude", "color": "red", "icon": "\u001b[2J", "label": "a\nb"},
                {"id": "Bad Id"},
                {"id": "x", "kind": "<b>"},
                {"label": "no id"},
                {"id": "codex", "color": "#12345g"}
            ]"##,
        );
        assert_eq!(problems.len(), 7, "{problems:?}");
        assert_eq!(looks.find("claude"), Looks::builtin().find("claude"));
        assert!(looks.find("x").is_none());
        assert_eq!(Looks::with("{").0.0, Looks::builtin().0);
        for icon in ["\t", " ", "", "abc", "U+0007", "U+D800", "\u{200b}"] {
            assert_eq!(parse_icon(icon), None, "{icon:?}");
        }
    }

    #[test]
    fn paints_each_glyph_like_the_agent_after_it() {
        let (looks, _) = Looks::with(TEAM);
        let claude = looks.glyph("claude");
        assert_eq!(
            looks.paint(&format!(
                "a {claude} claude  b {claude} claude-team  {claude} other"
            )),
            format!(
                "a \x1b[38;2;217;119;87m{claude}\x1b[0m claude  b \x1b[38;2;175;135;255m{claude}\x1b[0m claude-team  {claude} other"
            )
        );
        assert!(looks.paint("\u{f313} nix build").contains("126;186;228"));
    }

    #[test]
    fn completions_try_the_longest_name_first() {
        let patterns = Looks::with(TEAM).0.complist();
        let claude = "\u{ec82}";
        assert_eq!(
            patterns[0],
            format!("=(#b)({claude} c)laude-team*=0=38;2;175;135;255")
        );
        assert!(patterns.contains(&"=(#b)(\u{f02ad} ag)y*=0=38;2;139;181;255".to_string()));
        assert!(Looks::default().complist().is_empty());
    }

    #[test]
    fn switched_off_there_is_nothing_to_draw() {
        let off = Looks::default();
        assert_eq!(off.glyph("claude"), "");
        assert_eq!(off.paint("\u{ec82} claude"), "\u{ec82} claude");
        assert_eq!(serde_json::to_string(off.list()).unwrap(), "[]");
    }

    #[test]
    fn the_configuration_directory_names_the_variant() {
        let of = |dir| variant("claude", dir);
        assert_eq!(
            of("/home/a/.config/claude-team/").as_deref(),
            Some("claude-team")
        );
        assert_eq!(of("/home/a/.claude-team").as_deref(), Some("claude-team"));
        for dir in [
            "",
            "/",
            "/home/a/.claude",
            "/x/claude-",
            "/x/claudette",
            "/x/codex-team",
        ] {
            assert_eq!(of(dir), None, "{dir}");
        }
        assert_eq!(of("/x/claude-a b"), None);
    }
}
