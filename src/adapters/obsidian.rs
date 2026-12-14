use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use yaml_rust2::parser::{Event, Parser};

const MAX_NOTE_BYTES: u64 = 64 * 1024;
const MAX_VAULT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 32;

#[derive(Default, Serialize)]
pub(super) struct VaultIndex {
    pub notes: Vec<Note>,
    pub skipped_oversized: usize,
    pub skipped_invalid: usize,
}

#[derive(Serialize)]
pub(super) struct Note {
    path: String,
    frontmatter: Value,
    wikilinks: BTreeSet<String>,
    tags: BTreeSet<String>,
}

pub(super) fn obsidian_vault_scan(path: &Path) -> Result<VaultIndex> {
    let path = std::path::absolute(path)?;
    ensure!(
        !path.components().any(|part| part == Component::ParentDir),
        "Vault path contains a parent component"
    );
    let root = open_root(&path)?;
    let mut scan = Scan::default();
    scan.directory(&root, Path::new(""), 0)?;
    scan.index
        .notes
        .sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(scan.index)
}

#[derive(Default)]
struct Scan {
    index: VaultIndex,
    entries: usize,
    bytes: u64,
}

impl Scan {
    fn directory(&mut self, directory: &Directory, relative: &Path, depth: usize) -> Result<()> {
        ensure!(depth <= MAX_DEPTH, "Vault exceeds the scan depth limit");
        let path = directory.entries_path();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            self.entries += 1;
            ensure!(
                self.entries <= MAX_ENTRIES,
                "Vault exceeds the scan entry limit"
            );
            let kind = entry.file_type()?;
            let name = entry.file_name();
            if kind.is_dir() {
                let child = Directory::open(entry.path())?;
                self.directory(&child, &relative.join(name), depth + 1)?;
            } else if kind.is_file()
                && Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            {
                self.note(&entry.path(), &relative.join(name))?;
            }
        }
        Ok(())
    }

    fn note(&mut self, path: &Path, relative: &Path) -> Result<()> {
        let file = open(path, false)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file(),
            "Vault note changed file type during scan"
        );
        if metadata.len() > MAX_NOTE_BYTES {
            self.index.skipped_oversized += 1;
            return Ok(());
        }
        let remaining = MAX_VAULT_BYTES - self.bytes;
        let mut bytes = Vec::new();
        let mut reader = file.take(MAX_NOTE_BYTES.min(remaining));
        reader.read_to_end(&mut bytes)?;
        let size = bytes.len() as u64;
        self.bytes += size;
        let updated_size = reader.get_ref().metadata()?.len();
        if updated_size > MAX_NOTE_BYTES {
            self.index.skipped_oversized += 1;
        } else {
            ensure!(
                updated_size <= remaining,
                "Vault exceeds the scan byte limit"
            );
            ensure!(updated_size == size, "Vault note changed size during scan");
            let note = relative
                .to_str()
                .context("Vault note path is not UTF-8")
                .and_then(|path| parse_note(path, &bytes));
            match note {
                Ok(note) => self.index.notes.push(note),
                Err(_) => self.index.skipped_invalid += 1,
            }
        }
        Ok(())
    }
}

struct Directory {
    #[cfg(target_os = "linux")]
    file: File,
    #[cfg(target_os = "macos")]
    path: PathBuf,
}

impl Directory {
    fn open(path: PathBuf) -> Result<Self> {
        let file = open(&path, true)?;
        #[cfg(target_os = "linux")]
        return Ok(Self { file });

        #[cfg(target_os = "macos")]
        {
            drop(file);
            Ok(Self { path })
        }
    }

    fn entries_path(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        return Path::new("/proc/self/fd").join(self.file.as_raw_fd().to_string());

        #[cfg(target_os = "macos")]
        return self.path.clone();
    }
}

#[cfg(target_os = "linux")]
fn open_root(path: &Path) -> Result<Directory> {
    // Hold each parent open while resolving the next component. O_NOFOLLOW
    // therefore protects both the requested root and every path inside it.
    let mut directory = Directory::open(PathBuf::from("/"))?;
    for part in path.components() {
        if let Component::Normal(name) = part {
            directory = Directory::open(directory.entries_path().join(name))?;
        }
    }
    Ok(directory)
}

#[cfg(target_os = "macos")]
fn open_root(path: &Path) -> Result<Directory> {
    Directory::open(path.to_owned())
}

fn open(path: &Path, directory: bool) -> std::io::Result<File> {
    #[cfg(target_os = "linux")]
    let no_links = libc::O_NOFOLLOW;
    #[cfg(target_os = "macos")]
    let no_links = libc::O_NOFOLLOW_ANY;
    let kind = if directory { libc::O_DIRECTORY } else { 0 };
    // Nonblocking open avoids waiting on a FIFO swapped in after enumeration.
    OpenOptions::new()
        .read(true)
        .custom_flags(no_links | kind | libc::O_NONBLOCK)
        .open(path)
}

fn parse_note(path: &str, bytes: &[u8]) -> Result<Note> {
    let text = std::str::from_utf8(bytes)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (frontmatter, body) = split_frontmatter(text)?;
    let mut note = Note {
        path: path.to_owned(),
        frontmatter,
        wikilinks: BTreeSet::new(),
        tags: BTreeSet::new(),
    };
    match note.frontmatter.get("tags") {
        Some(Value::Array(tags)) => {
            for tag in tags.iter().filter_map(Value::as_str) {
                insert_tag(&mut note.tags, tag);
            }
        }
        Some(Value::String(tags)) => {
            for tag in tags.split(|ch: char| ch == ',' || ch.is_whitespace()) {
                insert_tag(&mut note.tags, tag);
            }
        }
        _ => (),
    }
    let mut fence = None;
    for line in body.lines() {
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next().filter(|ch| matches!(ch, '`' | '~'));
        if let Some(marker) = marker {
            let count = trimmed.chars().take_while(|&ch| ch == marker).count();
            if count >= 3 {
                if fence.is_none() {
                    fence = Some((marker, count));
                    continue;
                }
                if fence.is_some_and(|(open, width)| {
                    open == marker && count >= width && trimmed[count..].trim().is_empty()
                }) {
                    fence = None;
                    continue;
                }
            }
        }
        if fence.is_none() {
            index_line(line, &mut note);
        }
    }
    Ok(note)
}

fn split_frontmatter(text: &str) -> Result<(Value, &str)> {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return Ok((Value::Null, text));
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if matches!(line.trim_end_matches(['\r', '\n']), "---" | "...") {
            let yaml = &rest[..offset];
            let value = if yaml.trim().is_empty() {
                Value::Object(Default::default())
            } else {
                // Alias expansion could exceed the note byte budget in memory.
                let mut parser = Parser::new_from_str(yaml);
                loop {
                    match parser.next_token()?.0 {
                        Event::StreamEnd => break,
                        Event::Alias(_) => {
                            anyhow::bail!("Obsidian frontmatter aliases are unsupported")
                        }
                        _ => (),
                    }
                }
                let mapping: serde_yaml_ng::Mapping = serde_yaml_ng::from_str(yaml)?;
                serde_json::to_value(mapping)?
            };
            return Ok((value, &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    anyhow::bail!("Unclosed Obsidian frontmatter")
}

fn index_line(line: &str, note: &mut Note) {
    let mut chars = line.char_indices().peekable();
    let mut previous = None;
    let mut ticks = 0;
    let mut can_link = true;
    while let Some((index, ch)) = chars.next() {
        if ch == '\\' {
            previous = chars.next().map(|(_, escaped)| escaped);
            continue;
        }
        if ch == '`' {
            let mut count = 1;
            while chars.next_if(|&(_, ch)| ch == '`').is_some() {
                count += 1;
            }
            if ticks == 0 {
                ticks = count;
            } else if ticks == count {
                ticks = 0;
            }
        } else if ticks == 0 {
            let tail = &line[index..];
            if can_link && let Some(after) = tail.strip_prefix("[[") {
                if let Some((inner, _)) = after.split_once("]]") {
                    let target = inner.split('|').next().unwrap_or_default().trim();
                    if !target.is_empty() {
                        note.wikilinks.insert(target.to_owned());
                    }
                    let end = index + inner.len() + 4;
                    while chars.next_if(|&(i, _)| i < end).is_some() {}
                    previous = Some(']');
                    continue;
                }
                can_link = false;
            }
            if ch == '#' && previous.is_none_or(|ch: char| ch.is_whitespace() || "([{".contains(ch))
            {
                let tag_end = tail[1..]
                    .find(|ch: char| !tag_character(ch))
                    .map_or(tail.len(), |end| end + 1);
                insert_tag(&mut note.tags, &tail[1..tag_end]);
            }
        }
        previous = Some(ch);
    }
}

fn tag_character(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '-' | '_' | '/')
}

fn insert_tag(tags: &mut BTreeSet<String>, raw: &str) {
    let tag = raw.strip_prefix('#').unwrap_or(raw);
    if tag.split('/').all(|part| !part.is_empty())
        && tag.chars().all(tag_character)
        && tag
            .chars()
            .any(|ch| ch.is_alphabetic() || matches!(ch, '_' | '-'))
    {
        tags.insert(tag.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_body_and_properties_without_treating_code_as_metadata() {
        let note = parse_note(
            "note.md",
            b"\xef\xbb\xbf---\r\ntags: '#work, shared'\r\npriority: 2\r\n---\r\n# Heading\n[[one|label]] [[one]] ![[two#Heading]] #shared #work/topic #123\n`#code [[code]]` \\#escaped\n~~~md\n#fenced [[fenced]]\n~~~\n",
        )
        .unwrap();
        assert_eq!(note.frontmatter["priority"], 2);
        assert_eq!(
            note.wikilinks,
            BTreeSet::from(["one".into(), "two#Heading".into()])
        );
        assert_eq!(
            note.tags,
            BTreeSet::from(["shared".into(), "work".into(), "work/topic".into()])
        );
    }

    #[test]
    fn handles_empty_or_malformed_notes() {
        let empty = parse_note("empty.md", b"").unwrap();
        assert_eq!(empty.frontmatter, Value::Null);
        assert!(empty.tags.is_empty());
        assert!(parse_note("bad.md", b"---\ntags: [unclosed\n---\n").is_err());
        assert!(parse_note("bad.md", b"---\ntitle: missing delimiter\n").is_err());
        assert!(parse_note("bad.md", b"---\ntarget: &target note\ncopy: *target\n---\n").is_err());
        assert!(parse_note("bad.md", b"\xff").is_err());
    }
}
