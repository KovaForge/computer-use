//! `hypr-computer skill [print|path|install|uninstall]`: the built-in agent
//! skill (`SKILL.md`), embedded in the CLI so any install can write it beside
//! itself and link it into agents' skill folders without touching the user's
//! own skills.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub const SKILL_MD: &str = include_str!("../../../../skills/hypr-computer/SKILL.md");

const SKILL_NAME: &str = "hypr-computer";

pub const USAGE: &str = "  skill [print]    print the built-in agent skill (SKILL.md)
  skill path       print where this install's SKILL.md lives
  skill install    write SKILL.md beside this install and link it into agents' skill folders
  skill uninstall  remove this install's skill links from agents' skill folders";

/// Runs `skill <args>`; `None` if they aren't one of its forms.
pub fn run(args: &[String]) -> Option<ExitCode> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["print"] => Some(print()),
        ["path"] => Some(path()),
        ["install"] => Some(install()),
        ["uninstall"] => Some(uninstall()),
        _ => None,
    }
}

fn print() -> ExitCode {
    let mut out = io::stdout().lock();
    match out.write_all(SKILL_MD.as_bytes()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => fail(&format!("can't write skill to stdout: {e}")),
    }
}

fn path() -> ExitCode {
    match exe_dir() {
        Ok(dir) => {
            println!("{}", skill_file(&dir).display());
            ExitCode::SUCCESS
        }
        Err(why) => fail(&why),
    }
}

fn install() -> ExitCode {
    let dir = match exe_dir() {
        Ok(dir) => dir,
        Err(why) => return fail(&why),
    };
    let Some(home) = home() else {
        return fail("HOME isn't set to an absolute path");
    };
    let skill_dir = skill_dir(&dir);
    let skill_file = skill_file(&dir);
    if let Err(why) = write_skill_atomic(&skill_dir, &skill_file) {
        return fail(&why);
    }
    println!("{}", skill_file.display());

    let skills_root = dir.join("skills");
    for target in active_targets(&home) {
        link_skill(&skill_dir, &skills_root, &target);
    }
    ExitCode::SUCCESS
}

fn uninstall() -> ExitCode {
    let dir = match exe_dir() {
        Ok(dir) => dir,
        Err(why) => return fail(&why),
    };
    let Some(home) = home() else {
        return fail("HOME isn't set to an absolute path");
    };
    let skills_root = dir.join("skills");
    let agents_root = home.join(".agents");
    let agents_skills = agents_root.join("skills");
    let mut failed = false;

    for target in all_targets(&home) {
        if !points_into_dir(&target, &skills_root) {
            continue;
        }
        match fs::remove_file(&target) {
            Ok(()) => {
                println!("removed {}", target.display());
                if let Some(parent) = target.parent() {
                    let _ = fs::remove_dir(parent);
                    if parent == agents_skills {
                        let _ = fs::remove_dir(&agents_root);
                    }
                }
            }
            Err(e) => {
                eprintln!("hypr-computer: can't remove {}: {e}", target.display());
                failed = true;
            }
        }
    }

    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn exe_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("can't find my own program: {e}"))?;
    let exe = fs::canonicalize(&exe).unwrap_or(exe);
    let dir = exe.parent().unwrap_or(Path::new("/")).to_path_buf();
    Ok(home()
        .map(|h| h.join(".local/lib/hypr-computer"))
        .filter(|lib| fs::canonicalize(lib).is_ok_and(|l| l == dir))
        .unwrap_or(dir))
}

fn skill_dir(exe_dir: &Path) -> PathBuf {
    exe_dir.join("skills").join(SKILL_NAME)
}

fn skill_file(exe_dir: &Path) -> PathBuf {
    skill_dir(exe_dir).join("SKILL.md")
}

fn write_skill_atomic(dir: &Path, file: &Path) -> Result<(), String> {
    let failed = |e: io::Error| format!("can't write {}: {e}", file.display());
    fs::create_dir_all(dir).map_err(failed)?;
    let tmp = dir.join(format!(".SKILL.md.hypr-computer.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&tmp)
        .and_then(|mut f| {
            f.set_permissions(fs::Permissions::from_mode(0o644))?;
            f.write_all(SKILL_MD.as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, file));
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(failed(e));
    }
    Ok(())
}

fn link_skill(src: &Path, skills_root: &Path, dst: &Path) {
    if let Ok(meta) = fs::symlink_metadata(dst) {
        if meta.file_type().is_symlink() && fs::read_link(dst).ok().as_deref() == Some(src) {
            return;
        }
        if !points_into_dir(dst, skills_root) {
            eprintln!(
                "hypr-computer: {} already exists (not hypr-computer's); left as it is",
                dst.display()
            );
            return;
        }
    }
    let Some(parent) = dst.parent() else {
        return;
    };
    if let Err(e) = fs::create_dir_all(parent) {
        eprintln!(
            "hypr-computer: can't create {} for agent skill: {e}",
            parent.display()
        );
        return;
    }
    let tmp = parent.join(format!(
        ".{SKILL_NAME}.hypr-computer-link.{}",
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp);
    let linked = symlink(src, &tmp).and_then(|()| fs::rename(&tmp, dst));
    match linked {
        Ok(()) => println!("linked {}", dst.display()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            eprintln!(
                "hypr-computer: can't link agent skill at {}: {e}",
                dst.display()
            );
        }
    }
}

fn points_into_dir(link: &Path, dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(link) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    let Ok(raw_target) = fs::read_link(link) else {
        return false;
    };
    let resolved = if raw_target.is_absolute() {
        raw_target
    } else {
        link.parent().unwrap_or(Path::new("/")).join(raw_target)
    };
    if resolved.starts_with(dir) {
        return true;
    }
    let canon_dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if resolved.starts_with(&canon_dir) {
        return true;
    }
    fs::canonicalize(link)
        .is_ok_and(|target| target.starts_with(dir) || target.starts_with(&canon_dir))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
}

fn env_dir(home: &Path, var: &str, default: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .unwrap_or_else(|| home.join(default))
}

/// Candidate skill link paths for `install`: always `~/.agents/skills/hypr-computer`
/// plus any existing client skill parent dirs.
fn active_targets(home: &Path) -> Vec<PathBuf> {
    let mut targets = vec![home.join(".agents/skills").join(SKILL_NAME)];
    let claude = home.join(".claude");
    if claude.is_dir() {
        targets.push(claude.join("skills").join(SKILL_NAME));
    }
    let codex = env_dir(home, "CODEX_HOME", ".codex");
    if codex.is_dir() {
        targets.push(codex.join("skills").join(SKILL_NAME));
    }
    let opencode = env_dir(home, "XDG_CONFIG_HOME", ".config").join("opencode");
    if opencode.is_dir() {
        targets.push(opencode.join("skills").join(SKILL_NAME));
    }
    let gemini = home.join(".gemini");
    if gemini.is_dir() {
        targets.push(gemini.join("skills").join(SKILL_NAME));
    }
    let agy_cli = gemini.join("antigravity-cli");
    let agy_cfg = gemini.join("config");
    if agy_cli.is_dir() || agy_cfg.is_dir() || agy_cfg.join("mcp_config.json").is_file() {
        targets.push(agy_cfg.join("skills").join(SKILL_NAME));
    }
    let cursor = home.join(".cursor");
    if cursor.is_dir() {
        targets.push(cursor.join("skills").join(SKILL_NAME));
    }
    targets
}

/// All 7 candidate skill link paths, checked on `uninstall`.
fn all_targets(home: &Path) -> Vec<PathBuf> {
    let codex = env_dir(home, "CODEX_HOME", ".codex");
    let opencode = env_dir(home, "XDG_CONFIG_HOME", ".config").join("opencode");
    let gemini = home.join(".gemini");
    vec![
        home.join(".agents/skills").join(SKILL_NAME),
        home.join(".claude/skills").join(SKILL_NAME),
        codex.join("skills").join(SKILL_NAME),
        opencode.join("skills").join(SKILL_NAME),
        gemini.join("skills").join(SKILL_NAME),
        gemini.join("config/skills").join(SKILL_NAME),
        home.join(".cursor/skills").join(SKILL_NAME),
    ]
}

fn fail(message: &str) -> ExitCode {
    eprintln!("hypr-computer: {message}");
    ExitCode::FAILURE
}
