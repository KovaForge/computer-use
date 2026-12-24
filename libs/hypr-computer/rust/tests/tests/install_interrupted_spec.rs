//! #170: an install that stops partway — a full disk mid-copy, Ctrl-C,
//! SIGTERM, SIGHUP — leaves the previous version fully in place: a v1.x
//! update its old binaries (all one version) and units, a fresh install
//! nothing, the v0.8 → v1.0 cutover v0.8 (put back from `<dir>.prev` when
//! v0.8's installer had moved it aside). Interface: tests/install/README.md,
//! "170-2: an interrupted install changes nothing".
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

#[path = "../spec170/mod.rs"]
mod spec170;

use std::fs;
use std::path::PathBuf;

use spec40::install::snapshot;
use spec40::{Lab, write_script};
use spec170::interrupt::{
    SKIP, assert_disk_full_hit, assert_interrupted, assert_says_restored, bash, disk_fakes,
    disk_full_after, inodes, inodes_at_interrupt, interrupt_at, run_in_group,
    run_interrupted_on_change, run_interrupted_when, v08, v08_hands_over_prev_dir,
};
use spec170::{assert_same, checkout_script, installed, installed_script, machine, seed_clients};

/// v1.0.0 installed with every client; v1.0.1 published as the latest.
fn v1_with_an_update(lab: &Lab) {
    seed_clients(lab);
    installed(lab);
    lab.publish("v1.0.1", &[], true, true);
}

/// `hypr-computer update`'s installer run.
fn update(lab: &Lab) -> std::process::Command {
    bash(lab, &installed_script(lab), &["--update"])
}

#[test]
fn a_full_disk_mid_update_leaves_the_previous_version() {
    let lab = Lab::for_installer();
    disk_fakes(&lab);
    v1_with_an_update(&lab);
    let before = machine(&lab, &SKIP);
    disk_full_after(&lab, 2);

    let ran = run_in_group(&lab, update(&lab));

    assert_disk_full_hit(&lab, &ran);
    assert!(
        !ran.success(),
        "a failed copy fails the update\n{}",
        ran.said()
    );
    assert_says_restored(&ran);
    assert_same(
        &before,
        &machine(&lab, &SKIP),
        "a failed copy must leave v1.0.0 fully in place (binaries all v1.0.0's, units, no temp file)",
    );
}

#[test]
fn ctrl_c_sigterm_or_sighup_during_an_update_leaves_the_previous_version() {
    for signal in ["INT", "TERM", "HUP"] {
        let lab = Lab::for_installer();
        v1_with_an_update(&lab);
        let before = machine(&lab, &SKIP);
        // In the self-check: the new files are in place by then.
        interrupt_at(&lab, "is-active", signal, "check");

        let ran = run_in_group(&lab, update(&lab));

        assert_interrupted(&lab, &ran);
        assert!(
            !ran.success(),
            "SIG{signal}: the update must fail\n{}",
            ran.said()
        );
        assert_says_restored(&ran);
        assert_same(
            &before,
            &machine(&lab, &SKIP),
            &format!("SIG{signal} mid-update must leave v1.0.0 fully in place"),
        );
    }
}

#[test]
fn ctrl_c_in_the_middle_of_the_copies_leaves_the_previous_version() {
    let lab = Lab::for_installer();
    v1_with_an_update(&lab);
    let before = machine(&lab, &SKIP);

    let (ran, sent) = run_interrupted_on_change(&lab, update(&lab), &lab.lib());

    assert!(
        sent,
        "the update never changed {}\n{}",
        lab.lib().display(),
        ran.said()
    );
    assert!(
        !ran.success(),
        "Ctrl-C must fail the update\n{}",
        ran.said()
    );
    assert_same(
        &before,
        &machine(&lab, &SKIP),
        "Ctrl-C mid-copy must leave v1.0.0 fully in place (no mixed versions, no temp file)",
    );
}

#[test]
fn an_interrupted_fresh_install_leaves_nothing() {
    for (how, disk) in [("Ctrl-C", false), ("a full disk", true)] {
        let lab = Lab::for_installer();
        seed_clients(&lab);
        lab.publish("v1.0.0", &[], false, true);
        let before = machine(&lab, &SKIP);
        if disk {
            disk_fakes(&lab);
            disk_full_after(&lab, 2);
        } else {
            interrupt_at(&lab, "is-active", "INT", "check");
        }

        let ran = run_in_group(
            &lab,
            bash(
                &lab,
                &checkout_script(),
                &["--yes", "--no-system", spec170::ALL],
            ),
        );

        if disk {
            assert_disk_full_hit(&lab, &ran);
        } else {
            assert_interrupted(&lab, &ran);
        }
        assert!(
            !ran.success(),
            "{how}: the install must fail\n{}",
            ran.said()
        );
        assert_same(
            &before,
            &machine(&lab, &SKIP),
            &format!("{how} during a fresh install must leave nothing of it"),
        );
        assert!(
            !lab.runtime_files().exists(),
            "{how}: {} is left",
            lab.runtime_files().display()
        );
    }
}

#[test]
fn an_interrupted_cutover_puts_v08_back_from_where_its_installer_moved_it() {
    for (how, disk) in [("Ctrl-C", false), ("a full disk", true)] {
        let lab = Lab::for_installer();
        v08(&lab);
        lab.publish("v1.0.0", &[], false, true);
        let before = machine(&lab, &SKIP);
        let handed_over = v08_hands_over_prev_dir(&lab);
        if disk {
            disk_fakes(&lab);
            disk_full_after(&lab, 2);
        } else {
            interrupt_at(&lab, "is-active", "INT", "check");
        }

        let ran = run_in_group(&lab, handed_over);

        if disk {
            assert_disk_full_hit(&lab, &ran);
        } else {
            assert_interrupted(&lab, &ran);
        }
        assert!(
            !ran.success(),
            "{how}: the cutover must fail\n{}",
            ran.said()
        );
        assert_says_restored(&ran);
        assert_same(
            &before,
            &machine(&lab, &SKIP),
            &format!(
                "{how} mid-cutover must put v0.8 back in {} as it was (no .prev left, nothing of v1.0)",
                lab.data_dir().display()
            ),
        );
        assert!(
            !lab.runtime_files().exists(),
            "{how}: {} is left",
            lab.runtime_files().display()
        );
    }
}

#[test]
fn ctrl_c_during_a_cutover_run_directly_leaves_v08() {
    let lab = Lab::for_installer();
    v08(&lab);
    lab.publish("v1.0.0", &[], false, true);
    let before = machine(&lab, &SKIP);
    interrupt_at(&lab, "is-active", "INT", "check");

    let ran = run_in_group(
        &lab,
        bash(&lab, &checkout_script(), &["--yes", "--no-system"]),
    );

    assert_interrupted(&lab, &ran);
    assert!(!ran.success(), "{}", ran.said());
    assert_says_restored(&ran);
    assert_same(
        &before,
        &machine(&lab, &SKIP),
        "Ctrl-C mid-cutover must leave v0.8 as it was, and nothing of v1.0",
    );
}

/// Putting back a file goes through a new file and a rename, as installing
/// one does: a file the new version's daemon or check may be running can't
/// be written over in place, and a rollback cut short must not leave one
/// half written. Each file the update had replaced is, after the rollback,
/// another file (inode) than the new version's, with the old bytes.
#[test]
fn a_rollback_puts_each_file_back_by_replacing_it_not_writing_over_it() {
    let lab = Lab::for_installer();
    v1_with_an_update(&lab);
    let before = machine(&lab, &SKIP);
    let old = inodes(&lab.lib());
    interrupt_at(&lab, "is-active", "INT", "check");

    let ran = run_in_group(&lab, update(&lab));

    assert_interrupted(&lab, &ran);
    assert_same(
        &before,
        &machine(&lab, &SKIP),
        "Ctrl-C mid-update must leave v1.0.0 fully in place",
    );
    let new = inodes_at_interrupt(&lab);
    let replaced: Vec<_> = new.iter().filter(|f| !old.contains(f)).collect();
    assert!(
        !replaced.is_empty(),
        "the update replaced no file in {} before the self-check: {new:?}",
        lab.lib().display()
    );
    let now = inodes(&lab.lib());
    for (name, inode) in replaced {
        assert!(
            !now.contains(&(name.clone(), *inode)),
            "{name} was put back by writing over the new version's file in place (inode {inode}), \
             not through a new file and a rename\n{}",
            ran.said()
        );
    }
}

/// The user's own program at ~/.local/bin/hypr-computer (not a link): the
/// install puts its link there, and a Ctrl-C right after puts the user's
/// file back byte for byte, not a link, and still undoes everything else:
/// the dirs it made, claude's and the client files' registrations, the
/// runtime dir, its temp dir.
#[test]
fn ctrl_c_after_the_command_link_puts_back_the_users_own_file_and_the_rest() {
    let lab = Lab::for_installer();
    seed_clients(&lab);
    lab.publish("v1.0.0", &[], false, true);
    let bin = lab.home().join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    let command = bin.join("hypr-computer");
    write_script(&command, "#!/bin/sh\necho my own hypr-computer\n");
    let tmp = lab.env.path("tmp");
    fs::create_dir(&tmp).unwrap();
    let before = machine(&lab, &SKIP);
    let mut install = bash(
        &lab,
        &checkout_script(),
        &["--yes", "--no-system", spec170::ALL],
    );
    install.env("TMPDIR", &tmp);
    let is_link = || fs::symlink_metadata(&command).is_ok_and(|m| m.file_type().is_symlink());

    let (ran, sent) = run_interrupted_when(&lab, install, is_link);

    assert!(
        sent,
        "the install never linked {}\n{}",
        command.display(),
        ran.said()
    );
    assert!(
        !ran.success(),
        "Ctrl-C must fail the install\n{}",
        ran.said()
    );
    assert_same(
        &before,
        &machine(&lab, &SKIP),
        "Ctrl-C after the link must put the user's own file back and undo the rest of the install",
    );
    assert!(
        !lab.runtime_files().exists(),
        "{} is left\n{}",
        lab.runtime_files().display(),
        ran.said()
    );
    let left: Vec<_> = fs::read_dir(&tmp)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert!(
        left.is_empty(),
        "the install's temp dir is left: {left:?}\n{}",
        ran.said()
    );
}

/// A Ctrl-C while the cutover removes v0.8 — the self-check and the
/// clients' re-pointing done, v0.8's moved-aside folder already gone —
/// leaves one working version, never neither: v1.0 installed (binaries, the
/// command, the socket, the clients on the shim) with nothing of v0.8 left
/// but its saved profiles, or v0.8 put back as it was. What the installer says
/// is what is there: "restored" only when v0.8 is back.
#[test]
fn ctrl_c_while_the_cutover_removes_v08_leaves_one_working_version() {
    let lab = Lab::for_installer();
    v08(&lab);
    lab.publish("v1.0.0", &[], false, true);
    let before = machine(&lab, &SKIP);
    let profiles = snapshot(&lab.data_dir().join("profiles"), &[]);
    let prev = PathBuf::from(format!("{}.prev", lab.data_dir().display()));
    let handed_over = v08_hands_over_prev_dir(&lab);

    let (ran, sent) = run_interrupted_when(&lab, handed_over, || !prev.exists());

    assert!(
        sent,
        "the cutover never removed {}\n{}",
        prev.display(),
        ran.said()
    );
    let after = machine(&lab, &SKIP);
    let says_restored = ran
        .lines()
        .iter()
        .any(|l| l.to_lowercase().contains("restored"));
    if after == before {
        assert_says_restored(&ran);
        return;
    }
    let dir = lab.data_dir();
    let mut left: Vec<String> = fs::read_dir(&dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    left.sort();
    let leftovers: Vec<_> = [".prev", ".new", ".failed"]
        .iter()
        .map(|x| PathBuf::from(format!("{}{x}", dir.display())))
        .filter(|p| p.exists())
        .collect();
    let link = fs::read_link(lab.home().join(".local/bin/hypr-computer")).ok();
    // Nothing of v0.8 (its server, its command): files of the v1.0.0 tree it
    // handed over may still be there when the removal was cut short.
    let v08_left = ["server.py", "bin"].iter().any(|f| dir.join(f).exists());
    let v10 = !v08_left
        && left.iter().any(|f| f == "profiles")
        && leftovers.is_empty()
        && snapshot(&dir.join("profiles"), &[]) == profiles
        && lab.lib().join("hypr-computer").is_file()
        && link.as_ref().is_some_and(|l| l.starts_with(lab.lib()))
        && lab.enabled("hypr-computer.socket");
    assert!(
        v10,
        "Ctrl-C while removing v0.8 left neither version: v0.8 isn't back as it was, and v1.0 isn't \
         whole (in {}: {left:?}; left over: {leftovers:?}; command: {link:?})\n{}\n{}",
        dir.display(),
        spec40::install::diff(&before, &after).join("\n"),
        ran.said()
    );
    lab.assert_points_at_shim("claude");
    lab.assert_points_at_shim("gemini");
    assert!(
        !says_restored,
        "v1.0 is installed, but the installer says the previous version was restored\n{}",
        ran.said()
    );
}
