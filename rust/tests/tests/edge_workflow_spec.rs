//! Immutable `edge` pre-release publishing in `.github/workflows/binaries.yml`.
#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;

fn binaries_workflow() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/binaries.yml");
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

#[test]
fn publish_edge_job_is_gated_to_main_pushes_with_scoped_write_permission() {
    let wf = binaries_workflow();
    let (before, job) = wf
        .split_once("\n  publish-edge:\n")
        .expect("binaries.yml must define a `publish-edge:` job");

    assert!(
        before.contains("permissions:\n  contents: read"),
        "workflow top-level permissions must stay read-only"
    );
    assert!(
        before.contains("actions/upload-artifact@v4"),
        "existing `build` job artifact upload must stay intact"
    );
    for needle in [
        "needs: [build, check]",
        "if: github.event_name == 'push' && github.ref == 'refs/heads/main'",
        "permissions:\n      contents: write",
    ] {
        assert!(
            job.contains(needle),
            "`publish-edge` must contain `{needle}`"
        );
    }
}

#[test]
fn publish_edge_packs_both_arches_and_creates_immutable_prerelease() {
    let wf = binaries_workflow();
    let (_, job) = wf
        .split_once("\n  publish-edge:\n")
        .expect("binaries.yml must define a `publish-edge:` job");

    for needle in [
        "build-version",
        "-edge.",
        "edge-${GITHUB_RUN_NUMBER}-",
        "install.sh build-version",
        "hypr-computer-linux-x86_64.tar.gz",
        "hypr-computer-linux-aarch64.tar.gz",
        "gh release create",
        "--target \"$GITHUB_SHA\"",
        "--prerelease",
        "--latest=false",
    ] {
        assert!(
            job.contains(needle),
            "`publish-edge` must contain `{needle}`"
        );
    }

    for forbidden in [
        "git push -f",
        "git push --force",
        "git tag -f",
        "--clobber",
        "gh release edit",
        "gh release upload",
    ] {
        assert!(
            !job.contains(forbidden),
            "`publish-edge` must not mutate releases/tags (`{forbidden}` fails under GitHub Immutable Releases)"
        );
    }
}
