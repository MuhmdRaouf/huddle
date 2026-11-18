mod support;

use std::cell::RefCell;
use std::path::Path;

use huddle_jobs::checks::Checks;
use huddle_jobs::driver::DriveError;
use huddle_jobs::launch::{LaunchError, LaunchRequest, launch};
use huddle_jobs::model::{Access, JobState};
use huddle_jobs::preflight::PreflightError;
use huddle_jobs::store::JobStore;
use support::{fake_harness_env, rig};

fn request(harness: &str, dir: &Path) -> LaunchRequest {
    LaunchRequest {
        harness: harness.to_string(),
        task: "Do the thing".to_string(),
        access: Access::Write,
        effort: None,
        dir: dir.to_path_buf(),
        checks: Checks::default(),
    }
}

#[test]
fn x35_launch_runs_the_steps_in_order() {
    let r = rig();
    let env = fake_harness_env(&r, "done", 0);
    let seen = RefCell::new(None);
    let launched = launch(
        &r.paths,
        &env,
        Path::new("/usr/bin/true"),
        request("opencode", &r.repo),
        |job| {
            let store = JobStore::for_repo(&r.paths, &r.repo);
            let on_disk = store.get(&job.id).expect("record exists on disk");
            assert_eq!(on_disk.state, JobState::Queued);
            let driver_started = store.job_dir(&job.id).join("driver.log").exists();
            *seen.borrow_mut() = Some((job.id.clone(), driver_started));
        },
    )
    .expect("launch");
    let (id, driver_started) = seen.into_inner().expect("callback ran");
    assert!(!driver_started, "the driver starts after the callback");
    assert_eq!(launched.job.id, id);
    let shape: Vec<char> = id.chars().collect();
    assert_eq!(shape.len(), 13, "{id}");
    assert_eq!(shape[6], '-', "{id}");
    assert!(
        launched.store.job_dir(&id).join("driver.log").exists(),
        "the driver started"
    );
}

#[test]
fn x35_launch_names_the_step_that_failed() {
    let r = rig();
    let error = launch(
        &r.paths,
        &r.env,
        Path::new("/usr/bin/true"),
        request("nope", &r.repo),
        |_| panic!("nothing is submitted for an unknown harness"),
    )
    .expect_err("unknown harness");
    assert!(
        matches!(error, LaunchError::Preflight(PreflightError::Unknown(_))),
        "{error:?}"
    );

    let env = fake_harness_env(&r, "done", 0);
    let bare = r.home.root().join("no-repo");
    std::fs::create_dir_all(&bare).expect("mkdir");
    let error = launch(
        &r.paths,
        &env,
        Path::new("/usr/bin/true"),
        request("opencode", &bare),
        |_| panic!("nothing is submitted outside a repository"),
    )
    .expect_err("no repository");
    assert!(
        matches!(error, LaunchError::Submit(DriveError::NotARepo { .. })),
        "{error:?}"
    );
}
