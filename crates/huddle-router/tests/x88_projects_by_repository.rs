// X88: projects roll worktrees up to their repository, and one project's history totals
// sum every key its rows were filed under, not just the display name.
use huddle_router::dashboard::PAGE;

const CORE_JS: &str = include_str!("../src/dashboard/core.js");
const PROJECTS_JS: &str = include_str!("../src/dashboard/pages/projects.js");
const DRAWERS_JS: &str = include_str!("../src/dashboard/drawers.js");

/// The `projects()` source in core.js, from its first line to its closing brace.
fn projects_source() -> String {
    let mut out = String::new();
    let mut on = false;
    for line in CORE_JS.lines() {
        if line.starts_with("function projects(){") {
            on = true;
        }
        if on {
            out.push_str(line);
            if line == "}" {
                break;
            }
        }
    }
    out
}

#[test]
fn x88_projects_are_keyed_by_repository() {
    let projects = projects_source();
    assert!(
        projects.contains("s.repo"),
        "projects() groups sessions on the repository key"
    );
    assert!(
        projects.contains("const keys=["),
        "projects() builds the list of history keys its members were filed under"
    );
    assert!(
        projects.contains("name,keys,"),
        "each project carries its member keys"
    );
    assert!(
        PAGE.contains("function projects(){"),
        "the served page carries the rolled-up projects()"
    );
}

#[test]
fn x88_project_totals_sum_every_member_key() {
    assert!(
        CORE_JS.contains("hOfProject"),
        "core.js defines a totals lookup over every member key"
    );
    assert!(
        !PROJECTS_JS.contains("hOf(HT.prj,p.name)"),
        "the Projects page reads a project's totals through hOfProject"
    );
    assert!(
        PROJECTS_JS.contains("hOfProject(HT.prj,p)"),
        "the Projects page passes the whole project to hOfProject"
    );
    assert!(
        !DRAWERS_JS.contains("hOf(HT.prj,p.name)"),
        "the project drawer reads a project's totals through hOfProject"
    );
    assert!(
        DRAWERS_JS.contains("hOfProject(HT.prj,p)"),
        "the project drawer passes the whole project to hOfProject"
    );
}
