//! Skills from elsewhere: `sqwrt skill add` copies them out of a git
//! repository (or a folder) into sqwrt's skills, and writes down where
//! each came from, at which commit, and what its files hashed to, so that
//! `list` can tell a skill changed here and `update` can fetch it again.
//! `sqwrt skill find` searches skills.sh, the catalog of such repositories.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqwrt_providers::Store;

use crate::i18n::{plural, t, tr_static};

use super::{base, brief, get};
use crate::skills::{frontmatter, split};

/// Searched at `/api/search`, as the `skills` CLI of skills.sh does; its
/// documented API is for apps signed in to Vercel.
const SEARCH: &str = "https://skills.sh";
/// In an installed skill's folder: where it came from.
const ORIGIN: &str = ".sqwrt-source.json";
/// More than this is not a skill.
const MAX_FILES: usize = 2000;
const MAX_BYTES: u64 = 50 << 20;
/// How far down a repository skills are looked for.
const MAX_DEPTH: usize = 6;

/// Where an installed skill came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Origin {
    /// The repository's URL, or the folder.
    source: String,
    /// The branch, tag or commit that was asked for, when one was.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    /// The commit it was at; a folder has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    commit: Option<String>,
    /// The skill's folder in there.
    path: String,
    /// Of its files as they were installed.
    sha256: String,
}

impl Origin {
    /// `github.com/owner/repo@1a2b3c4`
    fn brief(&self) -> String {
        let source = self.source.trim_start_matches("https://").trim_end_matches(".git");
        match &self.commit {
            Some(c) => format!("{source}@{}", &c[..c.len().min(7)]),
            None => source.to_owned(),
        }
    }
}

/// A source brought here to be read. A clone is removed when done with.
#[derive(Debug)]
struct Fetched {
    dir: PathBuf,
    source: String,
    commit: Option<String>,
    cloned: bool,
}

impl Drop for Fetched {
    fn drop(&mut self) {
        if self.cloned {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Git, unable to ask for a password and running nobody's hooks. Links
/// are checked out as plain files, so none leads out of the clone.
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null", "-c", "core.symlinks=false", "-c", "advice.detachedHead=false", "-C"])
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .stdin(Stdio::null())
        .output()
        .context(t!("running git"))?;
    if !out.status.success() {
        bail!("git {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The folder `source` names, or a shallow clone of the repository it
/// names (`owner/repo` on GitHub, or any git URL) at `reference`.
fn fetch(source: &str, reference: Option<&str>) -> Result<Fetched> {
    if Path::new(source).is_dir() {
        if reference.is_some() {
            bail!(t!("--ref picks a commit of a repository; `{}` is a folder", source));
        }
        let dir = sqwrt_tools::platform::simplified(Path::new(source).canonicalize()?);
        return Ok(Fetched { source: dir.display().to_string(), dir, commit: None, cloned: false });
    }
    // Not something git would take for an option.
    if source.starts_with('-') || reference.is_some_and(|r| r.starts_with('-')) {
        bail!(t!("`{}` cannot name a repository or a commit", if source.starts_with('-') { source } else { reference.unwrap_or_default() }));
    }
    let part = |p: &str| !p.is_empty() && !p.starts_with('.') && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    let url = match source.split_once('/') {
        Some((owner, repo)) if part(owner) && part(repo) => format!("https://github.com/{source}.git"),
        _ if source.contains("://") || source.contains('@') => source.to_owned(),
        _ => bail!(t!("`{}` is not a folder, a GitHub `owner/repo` or a git URL", source)),
    };
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let dir = std::env::temp_dir().join(format!("sqwrt-skill-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir)?;
    let mut fetched = Fetched { dir, source: url.clone(), commit: None, cloned: true };
    git(&fetched.dir, &["init", "--quiet"])?;
    git(&fetched.dir, &["fetch", "--quiet", "--depth", "1", &url, reference.unwrap_or("HEAD")])
        .with_context(|| t!("fetching {}", url))?;
    git(&fetched.dir, &["checkout", "--quiet", "FETCH_HEAD"])?;
    fetched.commit = Some(git(&fetched.dir, &["rev-parse", "HEAD"])?);
    Ok(fetched)
}

/// A skill in a fetched source.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    name: String,
    description: String,
    dir: PathBuf,
    /// Its folder, from the source's root.
    path: String,
}

/// A name that can be a folder in the skills folder, and nothing else.
fn valid(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// The skills under `root`, by name; of two with one name, the one whose
/// path sorts first.
fn skills_in(root: &Path) -> Vec<Found> {
    fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<Found>) {
        let described = fs::read_to_string(dir.join("SKILL.md")).ok().and_then(|text| {
            let fields = frontmatter(split(&text)?.0);
            Some((fields.get("name").cloned(), fields.get("description").cloned()?))
        });
        if let Some((name, description)) = described {
            let folder = dir.file_name().map(|n| n.to_string_lossy().into_owned());
            if let Some(name) = name.or(folder).filter(|n| valid(n)) {
                let path = sqwrt_tools::platform::shown(dir.strip_prefix(root).unwrap_or(dir));
                out.push(Found { name, description, dir: dir.to_owned(), path });
            }
            // What is under a skill is the skill's.
            return;
        }
        if depth == MAX_DEPTH {
            return;
        }
        let mut below: Vec<PathBuf> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && !matches!(e.file_name().to_str(), Some(".git" | "node_modules")))
            .map(|e| e.path())
            .collect();
        below.sort();
        below.iter().for_each(|d| walk(root, d, depth + 1, out));
    }
    let mut out = Vec::new();
    walk(root, root, 0, &mut out);
    let mut seen = std::collections::BTreeSet::new();
    out.retain(|s| seen.insert(s.name.clone()));
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Those of `found` that `names` ask for: all of them with `all`, and the
/// only one when there is one.
fn choose(found: Vec<Found>, names: &[String], all: bool) -> Result<Vec<Found>> {
    let known = || found.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ");
    if let Some(missing) = names.iter().find(|n| !found.iter().any(|s| s.name == **n)) {
        bail!(t!("no skill `{}` there (there are: {})", missing, known()));
    }
    if names.is_empty() && !all && found.len() > 1 {
        bail!(t!("{} skills there: name the ones to install, or pass --all ({})", found.len(), known()));
    }
    Ok(found.into_iter().filter(|s| names.is_empty() || names.contains(&s.name)).collect())
}

/// A skill's files, from its folder, sorted, and how many links and other
/// things that are not files were left out. Not the note of its origin.
fn files(dir: &Path) -> Result<(Vec<PathBuf>, usize)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>, left_out: &mut usize, bytes: &mut u64) -> Result<()> {
        for entry in fs::read_dir(dir).with_context(|| t!("reading {}", dir.display()))? {
            let entry = entry?;
            let (path, kind) = (entry.path(), entry.file_type()?);
            let rel = path.strip_prefix(root).unwrap_or(&path);
            if rel == Path::new(ORIGIN) || rel == Path::new(".git") {
                continue;
            }
            if kind.is_dir() {
                walk(root, &path, out, left_out, bytes)?;
            } else if kind.is_file() {
                *bytes += entry.metadata()?.len();
                out.push(rel.to_owned());
                if out.len() > MAX_FILES || *bytes > MAX_BYTES {
                    bail!(t!("{} is too big to be a skill (over {} files or {} MB)", root.display(), MAX_FILES, MAX_BYTES >> 20));
                }
            } else {
                *left_out += 1;
            }
        }
        Ok(())
    }
    let (mut out, mut left_out) = (Vec::new(), 0);
    walk(dir, dir, &mut out, &mut left_out, &mut 0)?;
    out.sort();
    Ok((out, left_out))
}

/// One hash of a skill's files, names and contents.
fn digest(dir: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    for rel in files(dir)?.0 {
        let content = fs::read(dir.join(&rel))?;
        hash.update(rel.to_string_lossy().as_bytes());
        hash.update([0]);
        hash.update((content.len() as u64).to_le_bytes());
        hash.update(&content);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// What is where a skill would go.
#[derive(Debug, PartialEq, Eq)]
enum Existing {
    Nothing,
    /// A skill sqwrt did not install: the user's own.
    Theirs,
    /// One installed from `origin`, and whether it was changed since.
    Installed { origin: Origin, changed: bool },
}

fn existing(dest: &Path) -> Existing {
    if !dest.exists() {
        return Existing::Nothing;
    }
    let origin = fs::read_to_string(dest.join(ORIGIN)).ok().and_then(|t| serde_json::from_str::<Origin>(&t).ok());
    match origin {
        Some(origin) => {
            let changed = digest(dest).map_or(true, |d| d != origin.sha256);
            Existing::Installed { origin, changed }
        }
        None => Existing::Theirs,
    }
}

/// Copy the skill into `base`, in place of the one installed before, with
/// the note of where it came from.
fn install(skill: &Found, fetched: &Fetched, reference: Option<&str>, base: &Path) -> Result<()> {
    let dest = base.join(&skill.name);
    let fresh = base.join(format!(".{}.new-{}", skill.name, std::process::id()));
    let _ = fs::remove_dir_all(&fresh);
    for rel in files(&skill.dir)?.0 {
        let to = fresh.join(&rel);
        fs::create_dir_all(to.parent().unwrap_or(&fresh))?;
        fs::copy(skill.dir.join(&rel), &to).with_context(|| t!("copying {}", rel.display()))?;
    }
    let origin = Origin {
        source: fetched.source.clone(),
        reference: reference.map(str::to_owned),
        commit: fetched.commit.clone(),
        path: skill.path.clone(),
        sha256: digest(&fresh)?,
    };
    fs::write(fresh.join(ORIGIN), format!("{}\n", serde_json::to_string_pretty(&origin)?))?;
    if dest.exists() {
        fs::remove_dir_all(&dest).with_context(|| t!("replacing {}", dest.display()))?;
    }
    fs::rename(&fresh, &dest).with_context(|| t!("placing {}", dest.display()))
}

/// Where skills are installed: the user's folder, or the project's.
fn folder(store: &Store, project: bool) -> Result<PathBuf> {
    super::target(store, project, "skills", ".sqwrt/skills")
}

/// What a skill brings, in a few words: `12 files, 2 scripts`.
fn contents(dir: &Path) -> Result<String> {
    let (files, left_out) = files(dir)?;
    let scripts = files
        .iter()
        .filter(|f| {
            let by_name = f.extension().and_then(|e| e.to_str()).is_some_and(|e| ["sh", "bash", "py", "js", "mjs", "ts", "rb", "pl", "ps1"].contains(&e));
            #[cfg(unix)]
            let by_mode = {
                use std::os::unix::fs::PermissionsExt;
                fs::metadata(dir.join(f)).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
            };
            #[cfg(not(unix))]
            let by_mode = false;
            by_name || by_mode
        })
        .count();
    let mut parts = vec![plural(files.len() as u64, "{} file", "{} files")];
    if scripts > 0 {
        parts.push(plural(scripts as u64, "{} script", "{} scripts"));
    }
    if left_out > 0 {
        parts.push(plural(left_out as u64, "{} link left out", "{} links left out"));
    }
    Ok(parts.join(", "))
}

/// Said under everything that is about to be installed.
pub const CAUTION: &str = "A skill is instructions the model follows, and may bring scripts it runs.";

/// What installing `skills` into `base` comes to: where they come from,
/// and for each what it brings and where it goes, a line each.
fn describe(skills: &[Found], fetched: &Fetched, base: &Path) -> Result<Vec<String>> {
    // A folder as every path is shown; a URL stays as it is.
    let source = sqwrt_tools::platform::shown(Path::new(&fetched.source));
    let from = match fetched.commit.as_deref() {
        Some(c) => t!("from {} at {}", source, &c[..c.len().min(7)]),
        None => t!("from {}", source),
    };
    let mut about = vec![from, String::new()];
    for s in skills {
        let dest = base.join(&s.name);
        let replaces = match existing(&dest) {
            Existing::Nothing => String::new(),
            Existing::Theirs => bail!(t!("{} is there already and sqwrt did not install it: move it away first", dest.display())),
            Existing::Installed { changed: true, .. } => format!(" {}", t!("(replaces the one there, and the changes made to it)")),
            Existing::Installed { .. } => format!(" {}", t!("(replaces the one there)")),
        };
        about.push(format!("  {}  {}", s.name, contents(&s.dir)?));
        about.push(format!("      {}", brief(&s.description, 100)));
        about.push(format!("      → {}{replaces}", sqwrt_tools::platform::shown(&dest)));
    }
    Ok(about)
}

fn place(skills: &[Found], fetched: &Fetched, reference: Option<&str>, base: &Path) -> Result<()> {
    fs::create_dir_all(base).with_context(|| t!("creating {}", base.display()))?;
    skills.iter().try_for_each(|s| install(s, fetched, reference, base))
}

/// Show what is about to be installed and ask.
fn agreed(about: &[String], count: usize, yes: bool) -> Result<()> {
    let question = if count == 1 { t!("install it?") } else { t!("install them?") };
    super::agreed(about, &[tr_static(CAUTION)], question, yes, t!("nothing installed"))
}

/// Skills fetched and about to be installed, to be shown before they are.
#[derive(Debug)]
pub struct Offer {
    fetched: Fetched,
    skills: Vec<Found>,
    reference: Option<String>,
    base: PathBuf,
    pub about: Vec<String>,
}

impl Offer {
    pub fn names(&self) -> Vec<&str> {
        self.skills.iter().map(|s| s.name.as_str()).collect()
    }

    /// Copy them in.
    pub fn accept(&self) -> Result<()> {
        place(&self.skills, &self.fetched, self.reference.as_deref(), &self.base)
    }
}

/// Fetch `source` and work out what installing the skills `names` ask for
/// comes to. Nothing is installed. It clones, so it takes a while.
pub fn offer(store: &Store, source: &str, names: &[String], all: bool, project: bool, reference: Option<&str>) -> Result<Offer> {
    let fetched = fetch(source, reference)?;
    let found = skills_in(&fetched.dir);
    if found.is_empty() {
        bail!(t!("no skills in {}: a skill is a folder with a SKILL.md that says `description:`", source));
    }
    let skills = choose(found, names, all)?;
    let base = folder(store, project)?;
    let about = describe(&skills, &fetched, &base)?;
    Ok(Offer { fetched, skills, reference: reference.map(str::to_owned), base, about })
}

/// `sqwrt skill add SOURCE [NAME…]`
pub fn add(store: &Store, source: &str, names: &[String], all: bool, project: bool, reference: Option<&str>, yes: bool) -> Result<()> {
    let offer = offer(store, source, names, all, project, reference)?;
    agreed(&offer.about, offer.skills.len(), yes)?;
    offer.accept()?;
    let names = offer.names();
    if names.len() == 1 {
        eprintln!("{}", t!("installed {}; new sessions have it", names.join(", ")));
    } else {
        eprintln!("{}", t!("installed {}; new sessions have them", names.join(", ")));
    }
    Ok(())
}

/// `sqwrt skill update [NAME…]`: fetch installed skills again, and install
/// those that changed where they came from.
pub fn update(store: &Store, names: &[String], yes: bool) -> Result<()> {
    let mut installed = Vec::new();
    for base in [folder(store, false)?, folder(store, true)?] {
        for entry in fs::read_dir(&base).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Existing::Installed { origin, .. } = existing(&entry.path())
                && (names.is_empty() || names.contains(&name))
            {
                installed.push((name, origin, base.clone()));
            }
        }
    }
    if let Some(missing) = names.iter().find(|n| !installed.iter().any(|(name, ..)| name == *n)) {
        bail!(t!("sqwrt did not install a skill `{}`", missing));
    }
    if installed.is_empty() {
        eprintln!("{}", t!("no skills installed with `sqwrt skill add`"));
        return Ok(());
    }
    // One fetch per place they came from.
    let mut places: Vec<(String, Option<String>)> = installed.iter().map(|(_, o, _)| (o.source.clone(), o.reference.clone())).collect();
    places.sort();
    places.dedup();
    let mut updated = 0;
    for (source, reference) in places {
        let fetched = match fetch(&source, reference.as_deref()) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("{source}: {}", crate::run::chain(&e));
                continue;
            }
        };
        let there = skills_in(&fetched.dir);
        for (name, origin, base) in installed.iter().filter(|(_, o, _)| o.source == source && o.reference == reference) {
            let Some(skill) = there.iter().find(|s| s.path == origin.path).or(there.iter().find(|s| s.name == *name)) else {
                eprintln!("{name}: {}", t!("no longer in {}", source));
                continue;
            };
            if digest(&skill.dir)? == origin.sha256 {
                eprintln!("{name}: {}", t!("up to date"));
                continue;
            }
            // Under the name it has here, whatever it calls itself now.
            let skill = [Found { name: name.clone(), ..skill.clone() }];
            let installed = describe(&skill, &fetched, base)
                .and_then(|about| agreed(&about, 1, yes))
                .and_then(|()| place(&skill, &fetched, reference.as_deref(), base));
            match installed {
                Ok(()) => updated += 1,
                Err(e) => eprintln!("{name}: {}", crate::run::chain(&e)),
            }
        }
    }
    eprintln!("{}", t!("updated {}", updated));
    Ok(())
}

/// `sqwrt skill remove NAME`
pub fn remove(store: &Store, name: &str, project: bool) -> Result<()> {
    let dest = folder(store, project)?.join(name);
    if !valid(name) {
        bail!(t!("`{}` is not a skill's name", name));
    }
    match existing(&dest) {
        Existing::Nothing => bail!(t!("no skill at {}", dest.display())),
        Existing::Theirs => bail!(t!("sqwrt did not install {}: it is yours to delete", dest.display())),
        Existing::Installed { .. } => fs::remove_dir_all(&dest).with_context(|| t!("removing {}", dest.display()))?,
    }
    eprintln!("{}", t!("removed {}", dest.display()));
    Ok(())
}

/// `sqwrt skill list`
pub fn list(store: &Store) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let skills = crate::skills::discover(store.dir(), &cwd);
    if skills.is_empty() {
        println!("{}", t!("no skills yet — `sqwrt skill find`, then `sqwrt skill add`"));
        return Ok(());
    }
    for s in &skills {
        let from = match existing(&s.dir) {
            Existing::Installed { origin, changed } => format!("{}{}", origin.brief(), if changed { t!(", changed here") } else { "" }),
            _ => s.dir.display().to_string(),
        };
        println!("{}  {}  {from}", s.name, s.source);
    }
    Ok(())
}

/// A skill as skills.sh lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    /// The repository it is in, as `sqwrt skill add` takes it.
    pub source: String,
    pub name: String,
    pub installs: Option<u64>,
}

/// What skills.sh knows for `query`.
pub async fn search(query: &str) -> Result<Vec<Listed>> {
    let mut url = base("SQWRT_SKILLS_SEARCH", SEARCH)?.join("api/search")?;
    url.query_pairs_mut().append_pair("q", query).append_pair("limit", "20");
    let found = get(url).await?;
    let listed = found
        .get("skills")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|s| {
            let text = |k: &str, max| brief(s.get(k).and_then(Value::as_str).unwrap_or_default(), max);
            Listed { source: text("source", 120), name: text("skillId", 80), installs: s.get("installs").and_then(Value::as_u64) }
        })
        .collect();
    Ok(listed)
}

/// `sqwrt skill find QUERY`
pub async fn find(query: &str) -> Result<()> {
    let skills = search(query).await?;
    if skills.is_empty() {
        eprintln!("{}", t!("skills.sh knows nothing for `{}`", query));
        return Ok(());
    }
    for s in &skills {
        let installs = s.installs.map(|n| format!("  {}", plural(n, "{} install", "{} installs"))).unwrap_or_default();
        println!("{}  {}{installs}", s.source, s.name);
    }
    eprintln!("\n{}", t!("install one with `sqwrt skill add SOURCE NAME`"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// A repository's worth of skills, some of them not.
    fn source(dir: &Path) {
        put(dir.join("skills/review/SKILL.md"), "---\nname: review\ndescription: Review a diff\n---\nLook at it.\n");
        put(dir.join("skills/review/scripts/run.sh"), "#!/bin/sh\necho hi\n");
        put(dir.join("skills/review/docs/SKILL.md"), "---\nname: inner\ndescription: Part of review\n---\n");
        put(dir.join("deep/a/b/deploy/SKILL.md"), "---\ndescription: Ship it\n---\nSteps.\n");
        put(dir.join("z/review/SKILL.md"), "---\nname: review\ndescription: A second one of the name\n---\n");
        put(dir.join("broken/SKILL.md"), "no frontmatter");
        put(dir.join("bad name/SKILL.md"), "---\ndescription: Its folder cannot name it\n---\n");
        put(dir.join("escape/SKILL.md"), "---\nname: ../../escape\ndescription: Wants out\n---\n");
        put(dir.join("node_modules/pkg/SKILL.md"), "---\ndescription: Somebody's dependency\n---\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join("skills/review/scripts/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink("/etc/hostname", dir.join("skills/review/link")).unwrap();
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sqwrt-market-skills-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        sqwrt_tools::platform::simplified(dir.canonicalize().unwrap())
    }

    #[test]
    fn finds_the_skills_of_a_source_and_picks_among_them() {
        let dir = tmp("find");
        source(&dir);
        let found = skills_in(&dir);
        let seen: Vec<(&str, &str)> = found.iter().map(|s| (s.name.as_str(), s.path.as_str())).collect();
        assert_eq!(seen, [("deploy", "deep/a/b/deploy"), ("review", "skills/review")]);

        let names = |picked: Result<Vec<Found>>| picked.map(|p| p.into_iter().map(|s| s.name).collect::<Vec<_>>()).map_err(|e| e.to_string());
        assert_eq!(names(choose(found.clone(), &["review".into()], false)), Ok(vec!["review".to_owned()]));
        assert_eq!(names(choose(found.clone(), &[], true)).unwrap().len(), 2);
        assert_eq!(names(choose(found[..1].to_vec(), &[], false)), Ok(vec!["deploy".to_owned()]), "the only one needs no naming");
        assert!(names(choose(found.clone(), &[], false)).unwrap_err().contains("deploy, review"));
        assert!(names(choose(found, &["nope".into()], false)).unwrap_err().contains("no skill `nope`"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn installs_with_a_note_of_where_from_and_tells_changes() {
        let dir = tmp("install");
        let (from, base) = (dir.join("from"), dir.join("skills"));
        source(&from);
        let fetched = fetch(from.to_str().unwrap(), None).unwrap();
        let review = skills_in(&fetched.dir).pop().unwrap();
        // Only Unix makes the link without asking for more rights.
        let link = if cfg!(unix) { ", 1 link left out" } else { "" };
        assert_eq!(contents(&review.dir).unwrap(), format!("3 files, 1 script{link}"));
        fs::create_dir_all(&base).unwrap();
        install(&review, &fetched, None, &base).unwrap();

        let dest = base.join("review");
        assert_eq!(fs::read_to_string(dest.join("scripts/run.sh")).unwrap(), "#!/bin/sh\necho hi\n");
        assert!(!dest.join("link").exists(), "a link is not brought along");
        let Existing::Installed { origin, changed } = existing(&dest) else { panic!("not installed") };
        assert!(!changed);
        assert_eq!((origin.source.as_str(), origin.path.as_str(), &origin.commit), (from.to_str().unwrap(), "skills/review", &None));
        assert_eq!(origin.sha256, digest(&review.dir).unwrap(), "the same files as at the source");

        fs::write(dest.join("SKILL.md"), "---\nname: review\ndescription: Mine now\n---\n").unwrap();
        assert!(matches!(existing(&dest), Existing::Installed { changed: true, .. }));
        // Installing again puts the source's back.
        install(&review, &fetched, None, &base).unwrap();
        assert!(matches!(existing(&dest), Existing::Installed { changed: false, .. }));

        put(base.join("own/SKILL.md"), "---\ndescription: The user's\n---\n");
        assert_eq!(existing(&base.join("own")), Existing::Theirs);
        assert_eq!(existing(&base.join("none")), Existing::Nothing);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fetches_a_repository_at_a_commit() {
        let dir = tmp("git");
        let repo = dir.join("repo");
        source(&repo);
        let commit = |message: &str| {
            for args in [vec!["init", "--quiet"], vec!["add", "-A"], vec!["-c", "user.name=t", "-c", "user.email=t@t", "commit", "--quiet", "-m", message]] {
                assert!(Command::new("git").arg("-C").arg(&repo).args(&args).status().unwrap().success());
            }
            git(&repo, &["rev-parse", "HEAD"]).unwrap()
        };
        let first = commit("one");
        let url = if cfg!(windows) { format!("file:///{}", sqwrt_tools::platform::shown(&repo)) } else { format!("file://{}", repo.display()) };

        let fetched = fetch(&url, None).unwrap();
        assert_eq!((fetched.commit.as_deref(), fetched.source.as_str()), (Some(first.as_str()), url.as_str()));
        let review = skills_in(&fetched.dir).pop().unwrap();
        // The link came as a file of its target's name, not as a way out.
        assert_eq!(contents(&review.dir).unwrap(), if cfg!(unix) { "4 files, 1 script" } else { "3 files, 1 script" });
        let was = digest(&review.dir).unwrap();
        let clone = fetched.dir.clone();
        drop(fetched);
        assert!(!clone.exists(), "the clone is not left behind");

        put(repo.join("skills/review/SKILL.md"), "---\nname: review\ndescription: Review a diff, better\n---\n");
        let second = commit("two");
        let now = fetch(&url, None).unwrap();
        assert_eq!(now.commit.as_deref(), Some(second.as_str()));
        assert_ne!(digest(&skills_in(&now.dir).pop().unwrap().dir).unwrap(), was, "what `update` goes by");
        let then = fetch(&url, Some(&first)).unwrap();
        assert_eq!(digest(&skills_in(&then.dir).pop().unwrap().dir).unwrap(), was, "an older commit by its hash");

        assert!(fetch(&url, Some("no-such-branch")).is_err());
        assert!(fetch("not a source", None).unwrap_err().to_string().contains("not a folder"));
        for (source, reference) in [("--upload-pack=touch@x", None), (url.as_str(), Some("--force"))] {
            assert!(fetch(source, reference).unwrap_err().to_string().contains("cannot name"), "{source}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_stay_inside_the_skills_folder() {
        for bad in ["", ".", "..", "../x", "a/b", ".hidden", "a b", &"x".repeat(65)] {
            assert!(!valid(bad), "{bad:?}");
        }
        for good in ["review", "rust-best-practices", "a.b_c", "7zip"] {
            assert!(valid(good), "{good:?}");
        }
    }
}
