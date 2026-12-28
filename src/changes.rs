//! Preview exactly the patch the owner will apply. Never stage in either working index.
use crate::{codeview, json::Json, model::TaskStatus, runner, store::AppState};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
};

#[derive(Clone, Debug)]
pub struct Receipt {
    pub base: String,
    pub tree: String,
    pub hashes: Vec<String>,
}
impl Receipt {
    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("base", Json::str(&self.base)),
            ("tree", Json::str(&self.tree)),
            (
                "hashes",
                Json::Arr(self.hashes.iter().map(Json::str).collect()),
            ),
        ])
    }
    pub fn parse(v: &Json) -> Option<Self> {
        let valid =
            |s: &String| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit());
        Some(Self {
            base: v.get_str("base").filter(valid)?,
            tree: v.get_str("tree").filter(valid)?,
            hashes: v.get_str_vec("hashes"),
        })
    }
}
fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args([
        "--no-optional-locks",
        "--literal-pathspecs",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "diff.external=",
    ]);
    cmd
}
fn bounded(cmd: &mut Command) -> Result<Vec<u8>, String> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    let result = child
        .stdout
        .take()
        .unwrap()
        .take(2_000_001)
        .read_to_end(&mut bytes);
    if result.is_err() || bytes.len() > 2_000_000 {
        let _ = child.kill();
        let _ = child.wait();
        return Err(
            "Patch too large for automatic application (2 MB limit). Inspect the worktree.".into(),
        );
    }
    if !child.wait().map_err(|e| e.to_string())?.success() {
        return Err("Git could not read this revision or worktree".into());
    }
    Ok(bytes)
}
fn text(cmd: &mut Command) -> Result<String, String> {
    String::from_utf8(bounded(cmd)?).map_err(|_| "Expected UTF-8 project paths".into())
}
fn head(dir: &Path) -> Result<String, String> {
    Ok(text(git(dir).args(["rev-parse", "--verify", "HEAD"]))?
        .trim()
        .into())
}

// Build a temporary Git tree including new, non-ignored files. The real index is untouched.
pub fn snapshot(dir: &Path) -> Result<String, String> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = std::env::temp_dir().join(format!(
        "sqad-index-{}-{}-{}",
        std::process::id(),
        crate::store::now_unix(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir(&temp).map_err(|e| e.to_string())?;
    let index = temp.join("index");
    let run = |args: &[&str]| text(git(dir).env("GIT_INDEX_FILE", &index).args(args));
    let result = (|| {
        run(&["read-tree", "HEAD"])?;
        run(&["add", "-A", "--", "."])?;
        Ok(run(&["write-tree"])?.trim().to_owned())
    })();
    let _ = fs::remove_file(index);
    let _ = fs::remove_dir(temp);
    result
}
struct Patch {
    base: String,
    tree: String,
    paths: Vec<String>,
    bytes: Vec<u8>,
    stats: String,
}
fn validate_path(dir: &Path, rel: &str) -> Result<(), String> {
    let mut path = dir.to_owned();
    for name in rel.split('/') {
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.ends_with([' ', '.'])
            || name.contains(['\\', ':'])
            || name.chars().any(char::is_control)
            || !codeview::allowed(name)
        {
            return Err(format!("Excluded path: {rel}"));
        }
        path.push(name);
        match fs::symlink_metadata(&path) {
            Ok(_) if codeview::is_link(&path) => return Err(format!("Link in path: {rel}")),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
            _ => {}
        }
    }
    Ok(())
}
fn patch(st: &AppState, id: u32) -> Result<Patch, String> {
    if st.lan_enabled || st.active_job.is_some() {
        return Err("Wait for local execution to finish".into());
    }
    let task = st.tasks.iter().find(|t| t.id == id).ok_or("Unknown task")?;
    if !task.kind.requires_write() || !matches!(task.status, TaskStatus::Review | TaskStatus::Done)
    {
        return Err("Review a completed write task first".into());
    }
    let root = &st.project_dir;
    let base = head(root)?;
    let tree = if let Some(r) = &task.applied {
        if r.base != base {
            return Err("HEAD changed after application. Review manually.".into());
        }
        r.tree.clone()
    } else {
        let dir = runner::existing_worktree(root, id)?;
        if base != head(&dir)? {
            return Err("Different commits. Reconcile the task branch manually.".into());
        }
        snapshot(&dir)?
    };
    let diff = |opts: &[&str]| {
        bounded(
            git(root)
                .args([
                    "diff",
                    "--no-textconv",
                    "--no-ext-diff",
                    "--no-renames",
                    "--no-color",
                    "--ignore-submodules=none",
                ])
                .args(opts)
                .args([&base, &tree, "--"]),
        )
    };
    let raw = String::from_utf8(diff(&["--raw", "-z"])?).map_err(|_| "Expected UTF-8 paths")?;
    let mut fields = raw.split_terminator('\0');
    let mut paths = Vec::new();
    while let Some(meta) = fields.next() {
        let rel = fields.next().ok_or("Malformed Git diff")?;
        if !meta
            .trim_start_matches(':')
            .split_whitespace()
            .take(2)
            .all(|s| matches!(s, "100644" | "100755" | "000000"))
        {
            return Err("Links and submodules require manual review".into());
        }
        validate_path(root, rel)?;
        paths.push(rel.to_owned());
        if paths.len() > 80 {
            return Err("Review changes to more than 80 files manually".into());
        }
    }
    if paths.is_empty() {
        return Err("No file changes to apply".into());
    }
    let bytes = diff(&[
        "--binary",
        "--full-index",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ])?;
    let stats = String::from_utf8_lossy(&diff(&["--stat"])?).into_owned();
    Ok(Patch {
        base,
        tree,
        paths,
        bytes,
        stats,
    })
}
fn signatures(dir: &Path, paths: &[String]) -> Result<Vec<String>, String> {
    paths
        .iter()
        .map(|rel| {
            validate_path(dir, rel)?;
            let path = dir.join(rel);
            if !path.try_exists().map_err(|e| e.to_string())? {
                return Ok("-".into());
            }
            if !path.is_file() {
                return Err(format!("Not a regular file: {rel}"));
            }
            Ok(
                text(git(dir).args(["hash-object", "--no-filters", "--", rel]))?
                    .trim()
                    .to_string(),
            )
        })
        .collect()
}
fn apply(root: &Path, patch: &Patch, reverse: bool, check: bool) -> Result<(), String> {
    let mut cmd = git(root);
    cmd.args(["apply", "--whitespace=nowarn"]);
    if reverse {
        cmd.arg("--reverse");
    }
    if check {
        cmd.arg("--check");
    }
    let mut child = cmd
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let sent = child.stdin.take().unwrap().write_all(&patch.bytes);
    if !child.wait().map_err(|e| e.to_string())?.success() || sent.is_err() {
        return Err("Patch conflicts with the current project. Inspect Git status.".into());
    }
    Ok(())
}
pub fn action(st: &mut AppState, input: &Json) -> Result<Json, String> {
    let id = input.get_u32("id").ok_or("Select a task")?;
    let p = patch(st, id)?;
    let idx = st.tasks.iter().position(|t| t.id == id).unwrap();
    let applied = st.tasks[idx].applied.clone();
    let reverse = applied.is_some();
    let action = input.get_str("action").unwrap_or_default();
    if action == "preview" {
        return Ok(Json::obj(vec![
            ("base", Json::str(&p.base)),
            ("tree", Json::str(&p.tree)),
            ("stats", Json::str(p.stats)),
            ("diff", Json::str(String::from_utf8_lossy(&p.bytes))),
            ("undo", Json::Bool(reverse)),
        ]));
    }
    if action != if reverse { "undo" } else { "apply" }
        || input.get_str("base").as_ref() != Some(&p.base)
        || input.get_str("tree").as_ref() != Some(&p.tree)
    {
        return Err("The result changed. Reopen the preview.".into());
    }
    let root = &st.project_dir;
    let mut staged = git(root);
    if !bounded(
        staged
            .args([
                "diff",
                "--no-ext-diff",
                "--cached",
                "--name-only",
                "HEAD",
                "--",
            ])
            .args(&p.paths),
    )?
    .is_empty()
    {
        return Err("Some affected files are staged. Inspect them in Git first.".into());
    }
    if let Some(r) = &applied {
        if signatures(root, &p.paths)? != r.hashes {
            return Err(
                "Files changed after application. Undo would overwrite newer edits.".into(),
            );
        }
    } else if !bounded(
        git(root)
            .args([
                "status",
                "--porcelain",
                "--ignored",
                "--untracked-files=all",
                "--",
            ])
            .args(&p.paths),
    )?
    .is_empty()
    {
        return Err(
            "Local changes or existing files overlap the patch. Resolve them first.".into(),
        );
    }
    apply(root, &p, reverse, true)?;
    apply(root, &p, reverse, false)?;
    let hashes = match signatures(root, &p.paths) {
        Ok(v) => v,
        Err(e) => {
            apply(root, &p, !reverse, false)?;
            return Err(e);
        }
    };
    st.tasks[idx].applied = (!reverse).then(|| Receipt {
        tree: p.tree.clone(),
        base: p.base.clone(),
        hashes,
    });
    if let Err(e) = st.save() {
        st.tasks[idx].applied = applied;
        apply(&st.project_dir, &p, !reverse, false)?;
        return Err(e);
    }
    st.broadcast();
    Ok(Json::Bool(true))
}
