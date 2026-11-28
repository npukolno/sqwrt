//! Agent Skills: folders with a `SKILL.md` whose frontmatter names the skill
//! and says when to use it. The model sees only the list; it loads a skill's
//! instructions with the `skill` tool when one fits, and the user can run one
//! as `/name`. Same layout as Claude's skills, so those work here too.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use sqwrt_tools::{Risk, Tool, ToolContext, ToolOutput};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub dir: PathBuf,
    /// Where it was found: project, user, or claude for compatibility.
    pub source: &'static str,
}

impl Skill {
    /// The instructions, without the frontmatter.
    pub fn body(&self) -> Result<String, String> {
        let text = fs::read_to_string(self.dir.join("SKILL.md")).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        Ok(split(&text).map_or(text.as_str(), |(_, body)| body).trim().to_owned())
    }

    /// What a model gets when the skill is loaded: where its files are and what to do.
    pub fn prompt(&self) -> Result<String, String> {
        Ok(format!("Skill `{}` (files in {}):\n\n{}", self.name, self.dir.display(), self.body()?))
    }
}

/// Skills visible from `cwd`, sorted by name. A project skill hides a user
/// skill of the same name; sqwrt's own folders win over Claude's.
pub fn discover(home: &Path, cwd: &Path) -> Vec<Skill> {
    discover_in(home, cwd, std::env::var_os("HOME").map(PathBuf::from))
}

fn discover_in(home: &Path, cwd: &Path, user_home: Option<PathBuf>) -> Vec<Skill> {
    let root = cwd.ancestors().find(|d| d.join(".git").exists()).unwrap_or(cwd);
    // Lowest priority first; later ones replace earlier ones by name.
    let mut places: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Some(h) = &user_home {
        places.push((h.join(".claude/skills"), "claude"));
    }
    places.push((home.join("skills"), "user"));
    places.push((root.join(".claude/skills"), "claude"));
    places.push((root.join(".sqwrt/skills"), "project"));

    let mut found = BTreeMap::new();
    for (dir, source) in places {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let dir = entry.path();
            let Ok(text) = fs::read_to_string(dir.join("SKILL.md")) else { continue };
            let Some((front, _)) = split(&text) else { continue };
            let fields = frontmatter(front);
            let name = fields.get("name").cloned().unwrap_or_else(|| entry.file_name().to_string_lossy().into_owned());
            let Some(description) = fields.get("description").cloned() else { continue };
            found.insert(name.clone(), Skill { name, description, dir, source });
        }
    }
    found.into_values().collect()
}

/// The list the system prompt carries.
pub fn render(skills: &[Skill]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n\n# Skills\n\nLoad a skill with the `skill` tool when the task matches its description, then follow it:",
    );
    for s in skills {
        out.push_str(&format!("\n- {}: {}", s.name, s.description));
    }
    out
}

/// `---\nfront\n---\nbody` → (front, body).
pub(crate) fn split(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix("---")?.trim_start_matches(['\r', '\n']);
    let end = rest.find("\n---")?;
    let body = &rest[end + 4..];
    Some((&rest[..end], body.split_once('\n').map_or("", |(_, b)| b)))
}

/// The flat `key: value` part of YAML frontmatter, including `>` and `|`
/// block values, which is all skills use.
pub(crate) fn frontmatter(front: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut lines = front.lines().peekable();
    while let Some(line) = lines.next() {
        let Some((key, value)) = line.split_once(':') else { continue };
        if key.starts_with(char::is_whitespace) || key.trim().is_empty() {
            continue;
        }
        let value = value.trim();
        let value = if matches!(value, ">" | "|" | ">-" | "|-") {
            let mut block = Vec::new();
            while let Some(next) = lines.peek() {
                if !next.starts_with(char::is_whitespace) && !next.is_empty() {
                    break;
                }
                block.push(next.trim());
                lines.next();
            }
            block.join(if value.starts_with('|') { "\n" } else { " " }).trim().to_owned()
        } else {
            value.trim_matches(['"', '\'']).to_owned()
        };
        out.insert(key.trim().to_owned(), value);
    }
    out
}

/// Loads a skill's instructions for the model.
pub struct SkillTool(pub Vec<Skill>);

impl Tool for SkillTool {
    fn name(&self) -> &str {
        "skill"
    }

    fn description(&self) -> &str {
        "Load a skill's instructions by name (see Skills in the system prompt). Returns the \
         instructions and the folder its other files are in."
    }

    fn input_schema(&self) -> Value {
        let names: Vec<&str> = self.0.iter().map(|s| s.name.as_str()).collect();
        json!({
            "type": "object",
            "properties": { "name": { "type": "string", "enum": names } },
            "required": ["name"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::ReadOnly
    }

    fn run<'a>(&'a self, input: Value, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let name = input.get("name").and_then(Value::as_str).unwrap_or_default();
            match self.0.iter().find(|s| s.name == name) {
                Some(skill) => match skill.prompt() {
                    Ok(p) => ToolOutput::ok(p),
                    Err(e) => ToolOutput::err(e),
                },
                None => ToolOutput::err(format!("no skill `{name}`")),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_and_finds_skills_by_priority() {
        let tmp = std::env::temp_dir().join(format!("sqwrt-skills-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let (home, repo) = (tmp.join("home"), tmp.join("repo"));
        fs::create_dir_all(repo.join(".git")).unwrap();
        let skill = |dir: PathBuf, text: &str| {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("SKILL.md"), text).unwrap();
        };
        skill(home.join("skills/review"), "---\nname: review\ndescription: Review a diff\n---\nuser version\n");
        skill(
            repo.join(".sqwrt/skills/review"),
            "---\nname: review\ndescription: >\n  Review the current diff\n  for bugs\n---\n\nLook at `git diff`.\n",
        );
        skill(repo.join(".claude/skills/deploy"), "---\nname: \"deploy\"\ndescription: 'Ship it'\nallowed-tools: Bash\n---\nSteps\n");
        skill(repo.join(".sqwrt/skills/broken"), "no frontmatter here");

        let found = discover_in(&home, &repo.join("src"), None);
        let names: Vec<_> = found.iter().map(|s| (s.name.as_str(), s.source)).collect();
        assert_eq!(names, [("deploy", "claude"), ("review", "project")]);
        assert_eq!(found[1].description, "Review the current diff for bugs");
        assert_eq!(found[1].body().unwrap(), "Look at `git diff`.");
        assert!(render(&found).contains("- deploy: Ship it"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
