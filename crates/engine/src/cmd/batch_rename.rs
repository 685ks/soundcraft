//! Batch Rename for tracks and clips: replace text, trim characters, add a prefix, suffix or
//! inserted text, and number the names, applied in that order to every target at once (one undo
//! step), as Pro Tools' Batch Track Rename and Batch Clip Rename dialogs do.

use super::*;
use crate::cmd;
use serde_json::json;
use soundcraft_model::{Route, TrackKind};

/// Longest track name (characters), as `track.rename` keeps.
const MAX_TRACK_NAME: usize = 64;
/// Longest clip name (characters).
const MAX_CLIP_NAME: usize = 256;
/// Longest text any one option may add or look for (characters).
const MAX_TEXT: usize = 256;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "track.batch_rename",
            "Batch Rename...",
            ["Track"],
            None,
            "{find?, replace?, matchCase?: true, clearExisting?: false, trimStart?: n, trimEnd?: n, prefix?, suffix?, insert?, insertAt?: n (characters from the start), number?: {start?: 1, increment?: 1, place?: before|after, separator?: \" \"}} — replace, then trim, then add, then number",
            has_tracks,
            track_batch_rename
        ),
        cmd!(
            "clip.batch_rename",
            "Batch Rename...",
            ["Clip"],
            None,
            "{find?, replace?, matchCase?: true, clearExisting?: false, trimStart?: n, trimEnd?: n, prefix?, suffix?, insert?, insertAt?: n (characters from the start), number?: {start?: 1, increment?: 1, place?: before|after, separator?: \" \"}} — replace, then trim, then add, then number",
            has_selection,
            clip_batch_rename
        ),
    ]
}

/// Where numbering goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Before,
    After,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Numbering {
    start: i64,
    increment: i64,
    place: Place,
    separator: String,
}

/// The options of a batch rename, read from command parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BatchRename {
    find: String,
    replace: String,
    match_case: bool,
    clear: bool,
    trim_start: usize,
    trim_end: usize,
    prefix: String,
    suffix: String,
    insert: String,
    insert_at: usize,
    number: Option<Numbering>,
}

fn text(cmd: &str, p: &Value, key: &str) -> Result<String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) if s.chars().count() <= MAX_TEXT && !s.chars().any(char::is_control) => Ok(s.clone()),
        Some(Value::String(_)) => Err(bad(cmd, format!("`{key}` must be at most {MAX_TEXT} printable characters"))),
        Some(_) => Err(bad(cmd, format!("`{key}` must be a string"))),
    }
}

fn count(cmd: &str, p: &Value, key: &str) -> Result<usize> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(0),
        Some(v) => v
            .as_u64()
            .filter(|n| *n <= MAX_CLIP_NAME as u64)
            .map(|n| n as usize)
            .ok_or_else(|| bad(cmd, format!("`{key}` must be a whole number from 0 to {MAX_CLIP_NAME}"))),
    }
}

fn int(cmd: &str, v: Option<&Value>, key: &str, default: i64) -> Result<i64> {
    match v {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_i64()
            .filter(|n| n.unsigned_abs() <= 1_000_000_000)
            .ok_or_else(|| bad(cmd, format!("`number.{key}` must be a whole number within ±1e9"))),
    }
}

impl BatchRename {
    pub fn parse(cmd: &str, p: &Value) -> Result<Self> {
        let number = match p.get("number") {
            None | Some(Value::Null) | Some(Value::Bool(false)) => None,
            Some(Value::Bool(true)) => Some(Numbering { start: 1, increment: 1, place: Place::After, separator: " ".into() }),
            Some(n @ Value::Object(_)) => Some(Numbering {
                start: int(cmd, n.get("start"), "start", 1)?,
                increment: int(cmd, n.get("increment"), "increment", 1)?,
                place: match n.get("place").and_then(Value::as_str) {
                    None | Some("after") => Place::After,
                    Some("before") => Place::Before,
                    Some(other) => return Err(bad(cmd, format!("`number.place` must be before or after, not `{other}`"))),
                },
                separator: match n.get("separator") {
                    None | Some(Value::Null) => " ".into(),
                    Some(_) => text(cmd, n, "separator")?,
                },
            }),
            Some(_) => return Err(bad(cmd, "`number` must be an object or a boolean")),
        };
        let r = BatchRename {
            find: text(cmd, p, "find")?,
            replace: text(cmd, p, "replace")?,
            match_case: p.get("matchCase").and_then(Value::as_bool).unwrap_or(true),
            clear: p.get("clearExisting").and_then(Value::as_bool).unwrap_or(false),
            trim_start: count(cmd, p, "trimStart")?,
            trim_end: count(cmd, p, "trimEnd")?,
            prefix: text(cmd, p, "prefix")?,
            suffix: text(cmd, p, "suffix")?,
            insert: text(cmd, p, "insert")?,
            insert_at: count(cmd, p, "insertAt")?,
            number,
        };
        if (BatchRename { match_case: false, ..r.clone() }) == BatchRename::default() {
            return Err(bad(cmd, "nothing to change: give find, clearExisting, trimStart, trimEnd, prefix, suffix, insert or number"));
        }
        Ok(r)
    }

    /// The new name of the `index`th target (0-based) now called `name`, at most `max` characters.
    pub fn apply(&self, name: &str, index: usize, max: usize) -> String {
        let mut s = if self.clear { String::new() } else { replace_text(name, &self.find, &self.replace, self.match_case) };
        let n = s.chars().count();
        s = s.chars().skip(self.trim_start).take(n.saturating_sub(self.trim_start).saturating_sub(self.trim_end)).collect();
        if !self.insert.is_empty() {
            let at = s.char_indices().nth(self.insert_at).map_or(s.len(), |(i, _)| i);
            s.insert_str(at, &self.insert);
        }
        s = format!("{}{s}{}", self.prefix, self.suffix);
        if let Some(num) = &self.number {
            let k = i64::try_from(index).unwrap_or(i64::MAX);
            let v = num.start.saturating_add(num.increment.saturating_mul(k));
            s = match num.place {
                Place::Before => format!("{v}{}{s}", num.separator),
                Place::After => format!("{s}{}{v}", num.separator),
            };
        }
        s.trim().chars().take(max).collect::<String>().trim().to_string()
    }
}

/// `name` with every `find` replaced by `with`; without `match_case`, letters match in any case.
fn replace_text(name: &str, find: &str, with: &str, match_case: bool) -> String {
    if find.is_empty() {
        return name.to_string();
    }
    if match_case {
        return name.replace(find, with);
    }
    let pattern: Vec<char> = find.chars().flat_map(char::to_lowercase).collect();
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len());
    let mut i = 0;
    while i < chars.len() {
        let mut lowered = Vec::with_capacity(pattern.len());
        let mut j = i;
        while j < chars.len() && lowered.len() < pattern.len() {
            lowered.extend(chars.get(j).into_iter().flat_map(|c| c.to_lowercase()));
            j += 1;
        }
        if lowered == pattern {
            out.push_str(with);
            i = j;
        } else {
            if let Some(c) = chars.get(i) {
                out.push(*c);
            }
            i += 1;
        }
    }
    out
}

fn track_batch_rename(e: &mut Engine, p: &Value) -> Result<Value> {
    const CMD: &str = "track.batch_rename";
    let opts = BatchRename::parse(CMD, p)?;
    let ids = tracks_param(e, CMD, p)?;
    if ids.is_empty() {
        return Err(bad(CMD, "select the tracks to rename, or give `tracks`"));
    }
    let s = e.session();
    // Session order, so numbering follows the tracks as they are shown.
    let ordered: Vec<(TrackId, String)> = s.tracks.iter().filter(|t| ids.contains(&t.id)).map(|t| (t.id, t.name.clone())).collect();
    let renamed: Vec<(TrackId, String)> = ordered.iter().enumerate().map(|(k, (id, name))| (*id, opts.apply(name, k, MAX_TRACK_NAME))).collect();
    if let Some((id, _)) = renamed.iter().find(|(_, n)| n.is_empty()) {
        let old = ordered.iter().find(|(i, _)| i == id).map(|(_, n)| n.as_str()).unwrap_or_default();
        return Err(bad(CMD, format!("`{old}` would have no name left")));
    }
    let mut seen = std::collections::HashSet::new();
    for (_, n) in &renamed {
        if !seen.insert(n.as_str()) {
            return Err(bad(CMD, format!("two tracks would both be named `{n}`")));
        }
    }
    if let Some(t) = s.tracks.iter().find(|t| !ids.contains(&t.id) && seen.contains(t.name.as_str())) {
        return Err(bad(CMD, format!("a track named `{}` already exists", t.name)));
    }
    let s = e.session_mut();
    for (id, name) in &renamed {
        let bus = s.track(*id).and_then(|track| match (track.kind, &track.mixer.input) {
            (TrackKind::Folder, Route::Bus(bus)) => Some(*bus),
            _ => None,
        });
        if let Some(track) = s.track_mut(*id) {
            track.name.clone_from(name);
        }
        if let Some(bus) = bus {
            let bus_name = super::track::unique_folder_bus_name(s, &format!("{name} Bus"), Some(bus));
            if let Some(b) = s.busses.iter_mut().find(|candidate| candidate.id == bus) {
                b.name = bus_name;
            }
        }
    }
    Ok(json!({"renamed": renamed.iter().map(|(id, n)| json!({"track": id.0, "name": n})).collect::<Vec<_>>()}))
}

fn clip_batch_rename(e: &mut Engine, p: &Value) -> Result<Value> {
    const CMD: &str = "clip.batch_rename";
    let opts = BatchRename::parse(CMD, p)?;
    let ids = clip_ids_param(e, p);
    let s = e.session();
    let renamed: Vec<(ClipId, String)> = ids
        .iter()
        .filter_map(|id| s.find_clip(*id).map(|(_, c)| (c.id, c.name.clone())))
        .enumerate()
        .map(|(k, (id, name))| (id, opts.apply(&name, k, MAX_CLIP_NAME)))
        .collect();
    if renamed.is_empty() {
        return Err(bad(CMD, "select the clips to rename, or give `clips`"));
    }
    if renamed.iter().any(|(_, n)| n.is_empty()) {
        return Err(bad(CMD, "a clip would have no name left"));
    }
    let s = e.session_mut();
    for (id, name) in &renamed {
        if let Some(c) = s.find_clip_mut(*id) {
            c.name.clone_from(name);
        }
    }
    Ok(json!({"renamed": renamed.iter().map(|(id, n)| json!({"clip": id.0, "name": n})).collect::<Vec<_>>()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(p: Value) -> BatchRename {
        BatchRename::parse("t", &p).unwrap()
    }

    #[test]
    fn options_apply_in_order() {
        let o = opts(json!({"find": "gtr", "replace": "Guitar", "matchCase": false}));
        assert_eq!(o.apply("GTR DI gtr", 0, 64), "Guitar DI Guitar");
        let o = opts(json!({"trimStart": 2, "trimEnd": 3}));
        assert_eq!(o.apply("01Vox_v2", 0, 64), "Vox");
        assert_eq!(o.apply("ab", 0, 64), "", "trimming past the end leaves nothing");
        let o = opts(json!({"prefix": "Dr ", "suffix": " L", "insert": "-", "insertAt": 3}));
        assert_eq!(o.apply("Kick", 0, 64), "Dr Kic-k L");
        let o = opts(json!({"clearExisting": true, "prefix": "Take", "number": {"start": 5, "increment": 2, "separator": "_"}}));
        assert_eq!((o.apply("x", 0, 64), o.apply("y", 3, 64)), ("Take_5".into(), "Take_11".into()));
        let o = opts(json!({"number": {"place": "before", "separator": ". "}}));
        assert_eq!(o.apply("Bass", 1, 64), "2. Bass");
        // Names are cut to the limit at a character boundary.
        let o = opts(json!({"suffix": "ééé"}));
        assert_eq!(o.apply("ab", 0, 4), "abéé");
    }

    #[test]
    fn bad_options_are_refused() {
        for p in [
            json!({}),
            json!({"trimStart": -1}),
            json!({"trimStart": 1e12}),
            json!({"prefix": 5}),
            json!({"prefix": "a\nb"}),
            json!({"number": {"place": "middle"}}),
            json!({"number": {"start": 1e15}}),
            json!({"number": 3}),
            json!({"find": "x".repeat(MAX_TEXT + 1)}),
        ] {
            assert!(BatchRename::parse("t", &p).is_err(), "{p}");
        }
        // Huge starts and increments saturate instead of overflowing.
        let o = opts(json!({"number": {"start": 1_000_000_000, "increment": 1_000_000_000}}));
        assert_eq!(o.apply("a", usize::MAX, 64), format!("a {}", i64::MAX));
    }

    #[test]
    fn tracks_and_clips_are_renamed_together_in_one_undo_step() {
        let mut e = crate::demo::demo_engine();
        e.execute("track.new", &json!({"count": 3, "name": "Gtr"})).unwrap();
        let names = |e: &Engine| e.session().tracks.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
        let before = names(&e);
        let gtrs: Vec<String> = before.iter().filter(|n| n.starts_with("Gtr")).cloned().collect();
        assert_eq!(gtrs.len(), 3, "{before:?}");
        let r = e.execute("track.batch_rename", &json!({"tracks": gtrs, "clearExisting": true, "prefix": "Guitar", "number": {"start": 1}})).unwrap();
        assert_eq!(r["renamed"].as_array().map(Vec::len), Some(3));
        let after = names(&e);
        for n in ["Guitar 1", "Guitar 2", "Guitar 3"] {
            assert!(after.iter().any(|t| t == n), "{after:?}");
        }
        assert!(e.undo());
        assert_eq!(names(&e), before, "one undo step");
        // A clash with another track, or between the renamed ones, changes nothing.
        let other = before.iter().find(|n| !n.starts_with("Gtr")).cloned().unwrap();
        let gtrs: Vec<String> = before.iter().filter(|n| n.starts_with("Gtr")).cloned().collect();
        assert!(e.execute("track.batch_rename", &json!({"tracks": [gtrs[0]], "clearExisting": true, "prefix": other})).is_err());
        assert!(e.execute("track.batch_rename", &json!({"tracks": gtrs, "clearExisting": true, "prefix": "Same"})).is_err());
        assert!(e.execute("track.batch_rename", &json!({"tracks": [gtrs[0]], "trimStart": 64})).is_err(), "no name left");
        assert_eq!(names(&e), before);
        // Clips: every given clip, numbered in the order given.
        let clips: Vec<u64> =
            e.session().tracks.iter().flat_map(|t| t.playlist().into_iter().flat_map(|p| p.clips.iter().map(|c| c.id.0))).take(2).collect();
        assert_eq!(clips.len(), 2, "the demo has clips");
        e.execute("clip.batch_rename", &json!({"clips": clips, "clearExisting": true, "prefix": "Take", "number": {"separator": "-"}})).unwrap();
        let clip_name = |e: &Engine, id: u64| e.session().find_clip(ClipId(id)).map(|(_, c)| c.name.clone()).unwrap();
        assert_eq!((clip_name(&e, clips[0]), clip_name(&e, clips[1])), ("Take-1".into(), "Take-2".into()));
        assert!(e.execute("clip.batch_rename", &json!({"clips": [999_999], "prefix": "x"})).is_err());
    }

    #[test]
    fn case_insensitive_replace_handles_unicode() {
        assert_eq!(replace_text("Straße STRASSE", "straße", "St", false), "St STRASSE");
        assert_eq!(replace_text("ÉCHO écho", "écho", "Echo", false), "Echo Echo");
        assert_eq!(replace_text("abc", "", "x", false), "abc");
    }
}
