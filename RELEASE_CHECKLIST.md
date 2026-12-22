# Release Checklist

What a person still has to do for a release. Everything a script can decide is in `scripts/release_check.sh`; when an item here can be automated, move it there and delete it here.

## Before The Release

- Set the version in `Cargo.toml`, build once so that `Cargo.lock` follows, and give the version an entry in `CHANGELOG`. That entry is the text of the release page, so write it for somebody who has never seen this repository; `scripts/release_notes.sh` prints it. No other file names the version.
- Read `README.md`, `nyancat.1`, `ARCHITECTURE.md` and `ROADMAP.md` against what changed since the last release. The tests only compare option names; whether the sentences are still true takes a reader.
- Watch it in a real terminal: a plain `nyancat`, a resize while it runs, Ctrl-Z and `fg`, and leaving with Ctrl-C.
- Install the systemd units as `README.md` describes, connect with a telnet client, and leave once with `q` and once with `^]quit`. The gate runs the unit's command, but not under systemd.
- Run `scripts/benchmark_callgrind.sh 1000` against the last row in [`ARCHITECTURE.md`](ARCHITECTURE.md#performance). Explain a difference or fix it, then add a row.

## Verification

From a clean working tree:

```bash
git status --short
scripts/release_check.sh
```

On Linux the script needs the musl target once per machine: `rustup target add "$(scripts/release_target.sh)"`.

If an output change is intentional, regenerate the baselines and review the diff before committing:

```bash
scripts/update_goldens.sh
git diff --stat tests/
```

The pull request that sets the version also rehearses the release workflow: everything but the last step, which publishes. It has to pass before the tag.

## Tagging

Tag the merge on `master`. The tag must be `v` followed by the version in `Cargo.toml`; the release workflow refuses anything else.

```bash
git switch master
git pull --ff-only
git tag -a vX.Y.Z -m "Release vX.Y.Z"
git push origin vX.Y.Z
```

Pushing the tag builds the Linux archive and publishes it with a `SHA256SUMS` file. Archives only come from that workflow, never from a local build, which may pick up flags such as `target-cpu=native` from `.cargo/config.toml`. A failed run leaves at most a draft and can be repeated. A published release is never replaced, so push the tag only after everything above is done.

Follow the run until it has published. It takes a few seconds to appear, and `RUN_ID` is the number that the first command lists:

```bash
gh run list -R andyyahu/nyancat-rust --workflow release.yml --branch vX.Y.Z
gh run watch RUN_ID -R andyyahu/nyancat-rust --exit-status
```

Name the repository in every `gh` command: this is a fork, and `gh` may pick the upstream one. Never create the release by hand, with `gh release create` or on the website. That publishes it without its files, and the workflow then refuses to add them.

## After The Release

- Look at what was published. It is neither a draft nor a prerelease, its text is the `CHANGELOG` entry, and its only files are the Linux archive and `SHA256SUMS`:

  ```bash
  gh release view vX.Y.Z -R andyyahu/nyancat-rust
  ```

- On a machine that did not build it, download the release into an empty directory, install it from there as `README.md` describes, and run it:

  ```bash
  gh release download vX.Y.Z -R andyyahu/nyancat-rust
  ```
