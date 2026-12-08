//! Build caches (#200): only listed cache folders under tracked projects, their worktrees or
//! folders Tamma recorded as its own go; sources, the person's files, links and shared folders
//! stay; receipts and events carry the category, bytes and counts, never a path. And the disk
//! check: low free space is a finding with the Free space action, and the flow measures, shows,
//! confirms, clears and measures again.

use super::*;

use caches::Category;

const SECTION: &str = caches::SECTION;

/// Writes `bytes` of data at `path`, making its folders.
fn put(path: &Path, bytes: usize) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, vec![3u8; bytes]).unwrap();
}

fn git(fx: &Fixture, dir: &Path, args: &[&str]) {
    fx.workspace
        .as_ref()
        .unwrap()
        .git()
        .cmd(dir)
        .args(args)
        .run()
        .unwrap();
}

/// A tracked project with a Rust crate and a web package, each with its build outputs, git
/// ignoring exactly those outputs. Returns the project folder.
fn project(fx: &mut Fixture) -> PathBuf {
    let repo = with_repo(fx);
    std::fs::write(
        repo.join(".gitignore"),
        "target/\nnode_modules/\n/web/dist/\n.next/\nnotes/\n",
    )
    .unwrap();
    put(&repo.join("Cargo.toml"), 10);
    put(&repo.join("src/main.rs"), 10);
    put(&repo.join("web/package.json"), 10);
    put(&repo.join("web/src/app.ts"), 10);
    // A `build` folder git tracks: the package's own build scripts, source.
    put(&repo.join("web/build/tool.js"), 10);
    git(fx, &repo, &["add", "-A"]);
    git(fx, &repo, &["commit", "-q", "--no-verify", "-m", "project"]);

    // Build outputs, each ignored by git.
    put(&repo.join("target/CACHEDIR.TAG"), 10);
    put(&repo.join("target/debug/app"), CHUNK);
    put(&repo.join("web/node_modules/left-pad/index.js"), CHUNK);
    put(&repo.join("web/dist/bundle.js"), CHUNK);
    put(&repo.join("web/.next/cache/x"), CHUNK);
    // Not caches: a `target` with no Cargo.toml beside it, an untracked `build` the person keeps
    // (next to a package.json but not ignored), a `dist` git doesn't ignore.
    put(&repo.join("notes/target/CACHEDIR.TAG"), 10);
    put(&repo.join("site/package.json"), 10);
    put(&repo.join("site/build/my-notes.txt"), 10);
    put(&repo.join("site/dist/draft.html"), 10);
    fx.projects.lock().unwrap().push(repo.clone());
    repo
}

fn rows(report: &Report) -> &[Row] {
    &section(report, SECTION).rows
}

/// Every stored event's payload, as text.
fn all_events(fx: &Fixture) -> Vec<String> {
    let page = fx.store.read_page(&EventQuery::after(Seq::ZERO)).unwrap();
    page.events
        .into_iter()
        .map(|e| format!("{} {}", e.event_type.as_str(), e.payload))
        .collect()
}

#[test]
fn rebuildable_caches_go_and_sources_and_the_persons_files_stay() {
    let mut fx = Fixture::new();
    let repo = project(&mut fx);
    let storage = fx.storage();

    let report = measure(&storage);
    for (id, want) in [("cargo_target", 1), ("node_modules", 1), ("web_build", 2)] {
        let r = row(&report, SECTION, id);
        assert!(r.bytes >= CHUNK as u64, "{id}: {r:?}");
        assert_eq!(r.clear_action, Some("cache.clear.rebuildable"), "{id}");
        assert_eq!(
            section(&report, SECTION).detail["folders"][id],
            want,
            "{id}"
        );
        assert!(r.path.is_none(), "a category row names no folder");
    }
    // Nothing Tamma recorded as its own, and no package cache: nothing to clear there.
    for id in ["cargo_shared_build", "xcode_derived_data", "cargo_registry"] {
        let r = row(&report, SECTION, id);
        assert_eq!((r.bytes, r.clear_action), (0, None), "{id}");
    }

    // The confirm step lists exactly the build outputs.
    let plan = storage.plan(SECTION, "web_build").unwrap();
    let mut listed = plan.paths.clone();
    listed.sort();
    let canon = tamma_core::paths::canonicalize(&repo).unwrap();
    assert_eq!(
        listed,
        vec![
            canon.join("web").join(".next").display().to_string(),
            canon.join("web").join("dist").display().to_string(),
        ]
    );

    for id in ["cargo_target", "node_modules", "web_build"] {
        let out = clear(&storage, &fx.store, SECTION, id, PERSON).unwrap();
        assert!(
            out["bytes_freed"].as_u64().unwrap() >= CHUNK as u64,
            "{id}: {out}"
        );
        assert_eq!(out["items_failed"], 0, "{id}: {out}");
        assert_eq!(out["category"], id, "the receipt names the category");
        assert_eq!(out["action"], "cache.clear.rebuildable");
    }
    for gone in ["target", "web/node_modules", "web/dist", "web/.next"] {
        assert!(!repo.join(gone).exists(), "{gone} is cleared");
    }
    for kept in [
        "Cargo.toml",
        "src/main.rs",
        "web/package.json",
        "web/src/app.ts",
        "web/build/tool.js",
        "notes/target/CACHEDIR.TAG",
        "site/build/my-notes.txt",
        "site/dist/draft.html",
    ] {
        assert!(repo.join(kept).is_file(), "{kept} is kept");
    }

    // Receipts and events: category, bytes and counts. No path, anywhere.
    let acts = fx.acts();
    assert_eq!(acts.len(), 4, "{acts:?}");
    for a in &acts {
        assert!(a.get("path").is_none(), "{a}");
        assert!(a["category"].is_string(), "{a}");
        assert_eq!(a["status"], "ok", "{a}");
        assert_eq!(a["actionId"], "cache.clear.rebuildable");
    }
    let summaries = fx.cleared_events();
    assert_eq!(summaries.len(), 3);
    for s in &summaries {
        assert_eq!(s["section"], SECTION);
        assert!(s["category"].is_string(), "{s}");
        assert!(s["bytes_freed"].as_u64().unwrap() > 0, "{s}");
    }
    let home = std::env::var("HOME").unwrap_or_default();
    for e in all_events(&fx) {
        if !e.starts_with("ACT.STORAGE.CLEARED") && !e.starts_with(CLEARED_EVENT) {
            continue;
        }
        for needle in [
            repo.display().to_string(),
            canon.display().to_string(),
            "node_modules/".into(),
            "/web".into(),
        ] {
            assert!(
                !e.contains(&needle),
                "an event names a path ({needle}): {e}"
            );
        }
        if !home.is_empty() {
            assert!(!e.contains(&home), "{e}");
        }
    }

    // Measured again: the rows are empty and offer nothing.
    let after = measure(&storage);
    for id in ["cargo_target", "node_modules", "web_build"] {
        assert_eq!(row(&after, SECTION, id).clear_action, None, "{id}");
    }
}

#[test]
fn without_git_nothing_in_a_project_is_offered() {
    let mut fx = Fixture::new();
    // A git workspace exists, but this project folder isn't a repository: git can't tell its
    // build outputs from the person's files.
    with_repo(&mut fx);
    let plain = fx._dir.path().join("plain");
    put(&plain.join("package.json"), 10);
    put(&plain.join("node_modules/a/index.js"), CHUNK);
    put(&plain.join("Cargo.toml"), 10);
    put(&plain.join("target/CACHEDIR.TAG"), 10);
    fx.projects.lock().unwrap().push(plain.clone());
    let report = measure(&fx.storage());
    assert!(
        rows(&report).iter().all(|r| r.clear_action.is_none()),
        "{report:?}"
    );

    // With no git at all the section says so, and offers nothing in any project.
    let fx = Fixture::new();
    fx.projects.lock().unwrap().push(plain.clone());
    let report = measure(&fx.storage());
    let s = section(&report, SECTION);
    assert_eq!(s.status, SectionStatus::Unavailable);
    assert!(s.rows.iter().all(|r| r.clear_action.is_none()));
    assert!(plain.join("node_modules/a/index.js").is_file());
}

#[cfg(unix)]
#[test]
fn a_link_is_never_a_cache_and_never_entered() {
    use std::os::unix::fs::symlink;
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    std::fs::write(repo.join(".gitignore"), "target\nnode_modules\nlinked\n").unwrap();
    put(&repo.join("Cargo.toml"), 10);
    put(&repo.join("package.json"), 10);
    git(&fx, &repo, &["add", "-A"]);
    git(&fx, &repo, &["commit", "-q", "--no-verify", "-m", "p"]);

    // Outside the project: something precious that looks like caches.
    let outside = fx._dir.path().join("outside");
    put(&outside.join("CACHEDIR.TAG"), 10);
    put(&outside.join("precious.txt"), CHUNK);
    put(&outside.join("pkg/package.json"), 10);
    put(&outside.join("pkg/node_modules/x.js"), CHUNK);
    // `target` and `node_modules` are links out of the project; `linked` is a folder link
    // whose target holds a package with node_modules.
    symlink(&outside, repo.join("target")).unwrap();
    symlink(&outside, repo.join("node_modules")).unwrap();
    symlink(&outside, repo.join("linked")).unwrap();
    fx.projects.lock().unwrap().push(repo.clone());

    let storage = fx.storage();
    let report = measure(&storage);
    for id in ["cargo_target", "node_modules", "web_build"] {
        let r = row(&report, SECTION, id);
        assert_eq!((r.bytes, r.clear_action), (0, None), "{id}: {r:?}");
        assert!(storage.plan(SECTION, id).unwrap().paths.is_empty(), "{id}");
    }
    assert!(outside.join("precious.txt").is_file());
    assert!(outside.join("pkg/node_modules/x.js").is_file());
}

#[test]
fn a_shared_build_folder_goes_only_when_tamma_recorded_it_as_its_own() {
    let mut fx = Fixture::new();
    let repo = project(&mut fx);
    let elsewhere = fx._dir.path().join("elsewhere");
    // A shared cargo build folder other tools use, and folders named like caches outside any
    // project: none was recorded, so none is touched, whatever its name.
    let shared = elsewhere.join("cargo-build");
    put(&shared.join("deps/a.rlib"), CHUNK);
    put(&elsewhere.join("target/CACHEDIR.TAG"), 10);
    put(&elsewhere.join("Cargo.toml"), 10);
    let storage = fx.storage();
    let report = measure(&storage);
    let r = row(&report, SECTION, "cargo_shared_build");
    assert_eq!((r.bytes, r.clear_action), (0, None));
    assert!(storage
        .plan(SECTION, "cargo_shared_build")
        .unwrap()
        .paths
        .is_empty());

    // Tamma's own: one under `R/caches`, and one it recorded in `R/caches/owned.json`.
    let own = fx.path("caches/cargo-build");
    put(&own.join("deps/b.rlib"), CHUNK);
    let derived = fx.path("caches/xcode-derived-data");
    put(&derived.join("Build/x.o"), CHUNK);
    let recorded = fx._dir.path().join("tamma-builds").join("cargo");
    put(&recorded.join("deps/c.rlib"), CHUNK);
    // Recorded by its real path; another spelling of it (through a link such as macOS's
    // `/var`) is not that record.
    let recorded = tamma_core::paths::canonicalize(&recorded).unwrap();
    // A folder inside Tamma's own folder is never a recorded shared cache, whatever it holds.
    let inside_tamma = fx.path("worktrees-ish");
    put(&inside_tamma.join("deps/d.rlib"), CHUNK);
    let inside_tamma = tamma_core::paths::canonicalize(&inside_tamma).unwrap();
    let record = |paths: &[&Path]| {
        let caches: Vec<Value> = paths
            .iter()
            .map(|p| serde_json::json!({"category": "cargo_shared_build", "path": p}))
            .collect();
        std::fs::write(
            fx.path("caches/owned.json"),
            serde_json::json!({ "caches": caches }).to_string(),
        )
        .unwrap();
    };
    // Recorded entries that would reach the home folder, Tamma's folder (or lie in it), the
    // project or a folder above them are refused; so is a relative one.
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    record(&[
        &recorded,
        &home,
        fx._dir.path(),
        &fx.root,
        &repo,
        &repo.join("target"),
        &inside_tamma,
        Path::new("relative/cargo"),
    ]);

    let plan = storage.plan(SECTION, "cargo_shared_build").unwrap();
    let mut listed = plan.paths.clone();
    listed.sort();
    let mut want = vec![own.display().to_string(), recorded.display().to_string()];
    want.sort();
    assert_eq!(listed, want);
    let out = clear(&storage, &fx.store, SECTION, "cargo_shared_build", PERSON).unwrap();
    assert_eq!(out["items_removed"], 2, "{out}");
    // Emptied, not removed: the build tool expects its folder.
    assert!(own.is_dir() && std::fs::read_dir(&own).unwrap().next().is_none());
    assert!(recorded.is_dir() && std::fs::read_dir(&recorded).unwrap().next().is_none());
    // The unrecorded shared folder and the lookalikes are untouched.
    assert!(shared.join("deps/a.rlib").is_file());
    assert!(elsewhere.join("target/CACHEDIR.TAG").is_file());
    assert!(repo.join("src/main.rs").is_file());
    assert!(inside_tamma.join("deps/d.rlib").is_file());

    // DerivedData of Tamma's own builds is its own row.
    clear(&storage, &fx.store, SECTION, "xcode_derived_data", PERSON).unwrap();
    assert!(!derived.join("Build/x.o").exists());
}

#[test]
fn package_managers_global_caches_need_the_higher_action() {
    let fx = Fixture::new();
    let anchor = fx._dir.path().join("cargo-home");
    let registry = anchor.join("registry");
    put(&registry.join("cache/x.crate"), CHUNK);
    fx.packages.lock().unwrap().push(caches::PackageCache {
        category: Category::CargoRegistry,
        anchor,
        path: registry.clone(),
    });
    let storage = fx.storage();
    let report = measure(&storage);
    let r = row(&report, SECTION, "cargo_registry");
    assert_eq!(r.clear_action, Some("cache.clear.package_global"));

    let matrix = tamma_decide::matrix::shipped_matrix();
    let level = |id: &str| matrix.action_by_id(id).unwrap().level;
    assert_eq!(level("cache.clear.rebuildable"), 30);
    assert!(level("cache.clear.package_global") > level("cache.clear.rebuildable"));
    assert!(level("cache.clear.package_global") < 101);

    // Not while an agent runs: its tool may be downloading into it.
    let agent = fx.agents.register(4_000_101);
    assert!(matches!(
        storage.plan(SECTION, "cargo_registry"),
        Err(ClearError::Active(_))
    ));
    drop(agent);
    // An agent that starts between the confirm step and the clear: nothing goes, and the clear
    // says the row is in use rather than reporting 0 bytes freed.
    let plan = storage.plan(SECTION, "cargo_registry").unwrap();
    let agent = fx.agents.register(4_000_102);
    let refused = storage.clear_and_record(
        &fx.store,
        SECTION,
        "cargo_registry",
        &plan.token,
        PERSON,
        |_| {},
    );
    assert!(matches!(refused, Err(ClearError::Active(_))), "{refused:?}");
    assert!(registry.join("cache/x.crate").is_file());
    drop(agent);
    let out = clear(&storage, &fx.store, SECTION, "cargo_registry", PERSON).unwrap();
    assert_eq!(out["action"], "cache.clear.package_global");
    assert!(registry.is_dir() && !registry.join("cache").exists());
    let acts = fx.acts();
    assert_eq!(acts[0]["category"], "cargo_registry");
    assert!(acts[0].get("path").is_none());

    // A row no category names is unknown.
    assert!(matches!(
        storage.plan(SECTION, "everything"),
        Err(ClearError::Unknown(_))
    ));
}

#[test]
fn a_worktrees_caches_wait_for_its_run() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    put(&repo.join("package.json"), 10);
    git(&fx, &repo, &["add", "-A"]);
    git(&fx, &repo, &["commit", "-q", "--no-verify", "-m", "p"]);
    let rec = worktree(&fx, &repo, "run-7");
    put(&rec.worktree_path.join("node_modules/x/index.js"), CHUNK);

    let storage = fx.storage();
    let report = measure(&storage);
    let r = row(&report, SECTION, "node_modules");
    assert_eq!(r.clear_action, Some("cache.clear.rebuildable"));
    assert_eq!(r.note, Some("in_use"), "its run is still going");
    assert!(matches!(
        storage.plan(SECTION, "node_modules"),
        Err(ClearError::Active(_))
    ));

    fx.finish("run-7");
    let plan = storage.plan(SECTION, "node_modules").unwrap();
    assert_eq!(plan.paths.len(), 1);
    // Checked again at the clear: the run came back, so its caches stay.
    fx.finished.lock().unwrap().clear();
    let out = storage.clear_and_record(
        &fx.store,
        SECTION,
        "node_modules",
        &plan.token,
        PERSON,
        |_| {},
    );
    assert!(matches!(out, Err(ClearError::Active(_))), "{out:?}");
    assert!(rec.worktree_path.join("node_modules/x/index.js").is_file());

    fx.finish("run-7");
    clear(&storage, &fx.store, SECTION, "node_modules", PERSON).unwrap();
    assert!(!rec.worktree_path.join("node_modules").exists());
    assert!(rec.worktree_path.join("package.json").is_file());
}

/// Every row of the section offers nothing, and no folder is listed to clear.
fn offers_nothing(storage: &Storage) {
    let report = measure(storage);
    for r in rows(&report) {
        assert_eq!(r.clear_action, None, "{r:?}");
        if Category::parse(&r.id).is_some() {
            assert!(
                storage.plan(SECTION, &r.id).unwrap().paths.is_empty(),
                "{r:?}"
            );
        }
    }
}

#[test]
fn a_folder_git_tracks_files_in_under_another_case_is_kept() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    // git on a disk that ignores case: `build/` is ignored, and `web/Build/keep.js` is tracked.
    git(&fx, &repo, &["config", "core.ignorecase", "true"]);
    std::fs::write(repo.join(".gitignore"), "build/\n").unwrap();
    put(&repo.join("web/package.json"), 10);
    put(&repo.join("web/Build/keep.js"), 10);
    git(&fx, &repo, &["add", "-A"]);
    git(&fx, &repo, &["add", "-f", "web/Build/keep.js"]);
    git(&fx, &repo, &["commit", "-q", "--no-verify", "-m", "p"]);
    // The build output lands in `web/build`: the same folder where case is ignored.
    put(&repo.join("web/build/out.js"), CHUNK);
    fx.projects.lock().unwrap().push(repo.clone());

    let storage = fx.storage();
    offers_nothing(&storage);
    assert!(repo.join("web/Build/keep.js").is_file());
    assert!(repo.join("web/build/out.js").is_file());
}

#[test]
fn a_project_inside_someone_elses_repository_is_not_judged_by_it() {
    let mut fx = Fixture::new();
    // A repository (say, a home folder kept in git) that ignores everything.
    let outer = with_repo(&mut fx);
    std::fs::write(outer.join(".gitignore"), "*\n").unwrap();
    // A project inside it that isn't a repository itself.
    let inner = outer.join("projects").join("site");
    put(&inner.join("package.json"), 10);
    put(&inner.join("node_modules/a/index.js"), CHUNK);
    put(&inner.join("dist/my-draft.html"), CHUNK);
    put(&inner.join("Cargo.toml"), 10);
    put(&inner.join("target/CACHEDIR.TAG"), 10);
    fx.projects.lock().unwrap().push(inner.clone());

    offers_nothing(&fx.storage());
    assert!(inner.join("dist/my-draft.html").is_file());
}

#[test]
fn a_cache_folder_holding_a_repository_is_kept() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    std::fs::write(repo.join(".gitignore"), "dist/\nnode_modules/\n").unwrap();
    put(&repo.join("package.json"), 10);
    git(&fx, &repo, &["add", "-A"]);
    git(&fx, &repo, &["commit", "-q", "--no-verify", "-m", "p"]);
    // `dist` is a worktree of the project (its `.git` is a file), and a package in
    // `node_modules` is a checkout with its own `.git` folder: work could live in either.
    git(&fx, &repo, &["worktree", "add", "-q", "dist"]);
    put(&repo.join("dist/unpushed.txt"), 10);
    put(&repo.join("node_modules/dev-pkg/.git/HEAD"), 10);
    put(&repo.join("node_modules/dev-pkg/index.js"), CHUNK);
    fx.projects.lock().unwrap().push(repo.clone());

    let storage = fx.storage();
    offers_nothing(&storage);
    assert!(repo.join("dist/unpushed.txt").is_file());
    assert!(repo.join("node_modules/dev-pkg/index.js").is_file());
}

#[cfg(unix)]
#[test]
fn a_package_cache_reached_through_a_link_is_refused() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    // `~/.cargo` is a link to somewhere else: the registry under it is not offered.
    let home = fx._dir.path().join("home");
    let elsewhere = fx._dir.path().join("elsewhere-cargo");
    put(&elsewhere.join("registry/cache/x.crate"), CHUNK);
    std::fs::create_dir_all(&home).unwrap();
    symlink(&elsewhere, home.join(".cargo")).unwrap();
    // And a cache that is Tamma's own folder: never a package cache.
    let in_tamma = fx.path("caches");
    std::fs::create_dir_all(&in_tamma).unwrap();
    fx.packages.lock().unwrap().extend([
        caches::PackageCache {
            category: Category::CargoRegistry,
            anchor: home.clone(),
            path: home.join(".cargo").join("registry"),
        },
        caches::PackageCache {
            category: Category::GradleCaches,
            anchor: fx.root.clone(),
            path: in_tamma,
        },
    ]);
    let storage = fx.storage();
    offers_nothing(&storage);
    assert!(elsewhere.join("registry/cache/x.crate").is_file());
}

#[test]
fn a_package_cache_variable_that_isnt_a_plain_absolute_folder_names_nothing() {
    let home = std::env::temp_dir().join("tamma-home");
    let home = tamma_core::paths::simplified(&home).to_path_buf();
    let base = home.join("cargo");
    let base_text = base.display().to_string();
    let dotted = home.join("x").join("..").join("cargo");
    let dotted_text = dotted.display().to_string();
    let registry = |value: Option<&str>| {
        let value = value.map(std::ffi::OsString::from);
        caches::package_caches_from(
            &|k| (k == "CARGO_HOME").then(|| value.clone()).flatten(),
            Some(home.clone()),
        )
        .into_iter()
        .find(|c| c.category == Category::CargoRegistry)
    };
    // Unset: the default under the home folder.
    let default = registry(None).unwrap();
    assert_eq!(default.anchor, home);
    assert_eq!(default.path, home.join(".cargo").join("registry"));
    // An absolute folder: that folder is the anchor.
    let set = registry(Some(&base_text)).unwrap();
    assert_eq!(
        (set.anchor, set.path),
        (base.clone(), base.join("registry"))
    );
    // Relative, or with `..`: that cache is left out, not replaced by the default.
    assert_eq!(registry(Some("cargo")), None);
    assert_eq!(registry(Some("../../cargo")), None);
    assert_eq!(registry(Some(&dotted_text)), None);
    // A relative home folder names no cache at all.
    assert!(caches::package_caches_from(&|_| None, Some(PathBuf::from("home"))).is_empty());
}

#[test]
fn low_free_space_is_a_finding_with_the_free_space_action_and_no_path() {
    let mut fx = Fixture::new();
    let repo = project(&mut fx);
    let root = fx.root.clone();
    let projects = fx.projects.clone();
    let places: disk::Places = Arc::new(move || {
        let projects = projects.lock().unwrap().clone();
        disk::places(&root, &projects)
    });
    let storage = |low_below: u64| {
        let s = Storage::with_gates(Gates {
            hold_runs: hold(&fx.finished),
            agents: fx.agents.clone(),
            launch_settle: Duration::ZERO,
        })
        .with_places(places.clone(), low_below);
        let s = Arc::new(s);
        for section in shipped_sections(&fx.locations()) {
            s.register(section);
        }
        s
    };

    // Every disk has room above 0 bytes: no finding.
    assert!(storage(0).low_space_finding().is_none());

    // Every disk is low below more than any disk holds.
    let low = storage(u64::MAX);
    let before = low.low_space_finding().expect("a low disk is a finding");
    assert_eq!(before.code, "DISK_SPACE_LOW");
    assert!(!before.healable);
    let action = before.action.clone().unwrap();
    assert_eq!(action["label"], "Free space");
    assert_eq!(action["flow"][0], "measure");
    assert!(action["breakdown"].is_null(), "nothing measured yet");
    assert!(action["disks"][0]["low"] == true);

    // measure → show: the report carries the disks and the size per category.
    let mut jobs: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
    low.start(true, |job| jobs.push(job));
    jobs.pop().unwrap()();
    let shown = low.report(|_| {});
    let report = &shown["report"];
    let breakdown = &report["breakdown"];
    for key in ["worktrees", "build_caches", "run_data", "logs"] {
        assert!(breakdown[key].is_u64(), "{key}: {breakdown}");
    }
    let caches_before = breakdown["build_caches"].as_u64().unwrap();
    assert!(caches_before >= 4 * CHUNK as u64, "{breakdown}");
    assert!(report["disks"][0]["roles"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tamma")));
    let finding = low.low_space_finding().unwrap();
    assert_eq!(
        finding.action.as_ref().unwrap()["breakdown"]["build_caches"],
        caches_before
    );
    // The finding is recorded as an event: no path in it.
    let text = serde_json::to_string(&finding).unwrap();
    for needle in [
        repo.display().to_string(),
        fx.root.display().to_string(),
        fx._dir.path().display().to_string(),
    ] {
        assert!(!text.contains(&needle), "{text}");
    }

    // confirm → clear → re-measure: the clear starts a new measurement itself.
    for id in ["cargo_target", "node_modules", "web_build"] {
        let plan = low.plan(SECTION, id).unwrap();
        let mut again: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
        low.clear_and_record(&fx.store, SECTION, id, &plan.token, PERSON, |job| {
            again.push(job);
        })
        .unwrap();
        assert_eq!(again.len(), 1, "the clear measures again");
        again.pop().unwrap()();
    }
    let after = low.report(|_| {});
    let caches_after = after["report"]["breakdown"]["build_caches"]
        .as_u64()
        .unwrap();
    assert!(
        caches_after < caches_before,
        "{caches_after} < {caches_before}"
    );
    assert_eq!(caches_after, 0);
}
