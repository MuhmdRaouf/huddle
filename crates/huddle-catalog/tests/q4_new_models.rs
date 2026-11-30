//! Q4: a model the provider lists that huddle does not know shows after the known ones, marked
//! new; an id from the network passes one plain-id rule or is dropped; a person names a model by
//! its neat name.

use huddle_catalog::models::{MAX_PLAIN_ID_BYTES, models_for, plain_id};
use huddle_catalog::providers::{Provider, provider_by_id, providers};
use huddle_catalog::shown::{MAX_NEW_SHOWN, RowKind, ShownList, Unresolved, resolve, shown_list};

fn provider(id: &str) -> &'static Provider {
    provider_by_id(id).expect("catalog provider")
}

fn strings(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn list(p: &str, live: Option<&[&str]>, picked: &[&str], written: &[&str]) -> ShownList {
    let live = live.map(strings);
    shown_list(
        provider(p),
        live.as_deref(),
        &strings(picked),
        &strings(written),
    )
}

fn rows(list: &ShownList) -> Vec<(&str, RowKind, &str)> {
    list.rows
        .iter()
        .map(|row| (row.id.as_str(), row.kind, row.name.as_str()))
        .collect()
}

#[test]
fn q4_plain_id_table() {
    let at_cap = format!("kimi-{}", "x".repeat(MAX_PLAIN_ID_BYTES - 5));
    let over = format!("kimi-{}", "x".repeat(MAX_PLAIN_ID_BYTES - 4));
    assert_eq!(MAX_PLAIN_ID_BYTES, 96);
    assert_eq!(over.len(), 97);
    let table: [(&str, bool); 22] = [
        ("glm-5.4[1m]", true),
        ("MiniMax-M3", true),
        ("qwen3.8-max", true),
        ("kimi-K_9.1", true),
        (at_cap.as_str(), true),
        (over.as_str(), false),
        ("../x", false),
        ("../../x", false),
        ("kimi-../x", false),
        ("a/b", false),
        ("a\\b", false),
        ("a b", false),
        ("glm-5\n", false),
        ("glm-5\0", false),
        ("glm-5\t", false),
        ("glm-5é", false),
        ("", false),
        (".glm", false),
        ("glm-5.4[1m][1m]", false),
        ("glm-5.4[2m]", false),
        ("glm-\"x", false),
        ("glm-$x", false),
    ];
    for (id, want) in table {
        assert_eq!(plain_id(id), want, "{id:?}");
    }
}

#[test]
fn q4_known_then_new_sorted_never_a_hostile_id() {
    let got = list(
        "zai",
        Some(&[
            "glm-9-zeta",
            "glm-5.4",
            "glm-../../x",
            "glm-6",
            "glm-5.3",
            "glm-a b",
        ]),
        &[],
        &[],
    );
    assert_eq!(
        rows(&got),
        [
            ("glm-5.4", RowKind::Known, "GLM 5.4"),
            ("glm-5.3", RowKind::Known, "GLM 5.3"),
            ("glm-6", RowKind::New, "GLM 6"),
            ("glm-9-zeta", RowKind::New, "GLM 9 Zeta"),
        ]
    );
    assert_eq!(got.more_new, 0);
}

#[test]
fn q4_kept_rows_are_picked_or_written_ids_the_list_lacks() {
    let got = list(
        "kimi",
        Some(&["kimi-k3", "kimi-k9"]),
        &["kimi-k8", "kimi-k9"],
        &["kimi-k2.6", "glm-5.4", "kimi-/../x"],
    );
    assert_eq!(
        rows(&got),
        [
            ("kimi-k3", RowKind::Known, "Kimi K3"),
            ("kimi-k9", RowKind::New, "Kimi K9"),
            ("kimi-k8", RowKind::Kept, "Kimi K8"),
            ("kimi-k2.6", RowKind::Kept, "Kimi K2.6"),
        ]
    );
}

#[test]
fn q4_a_failed_listing_has_no_new_rows() {
    let got = list("kimi", None, &["kimi-k9"], &[]);
    let built_in = provider("kimi").builtin.len();
    assert_eq!(got.rows.len(), built_in + 1);
    assert!(
        got.rows[..built_in]
            .iter()
            .all(|r| r.kind == RowKind::Known)
    );
    assert_eq!(got.rows[built_in].kind, RowKind::Kept);
    assert_eq!(got.more_new, 0);
}

#[test]
fn q4_at_most_twenty_new_rows_and_a_count_of_the_rest() {
    let ids: Vec<String> = (10..40).map(|n| format!("kimi-n{n}")).collect();
    let live: Vec<&str> = ids.iter().map(String::as_str).collect();
    let got = list("kimi", Some(&live), &[], &[]);
    assert_eq!(MAX_NEW_SHOWN, 20);
    assert_eq!(got.rows.len(), 20);
    assert_eq!(got.more_new, 10);
    assert_eq!(got.rows[0].id, "kimi-n10");
    assert_eq!(got.rows[19].id, "kimi-n29");
    let picked = list("kimi", Some(&live), &["kimi-n39"], &[]);
    assert_eq!(picked.rows.len(), 20, "a picked new id takes a place");
    assert!(picked.rows.iter().any(|r| r.id == "kimi-n39"));
    assert_eq!(picked.more_new, 10);
}

#[test]
fn q4_equal_names_show_their_ids() {
    let got = list("kimi", Some(&["kimi-k3", "kimi-K3", "kimi-k9"]), &[], &[]);
    let shown: Vec<&str> = got.rows.iter().map(|r| r.shown.as_str()).collect();
    assert_eq!(shown, ["Kimi K3 (kimi-k3)", "Kimi K3 (kimi-K3)", "Kimi K9"]);
    let names: Vec<&str> = got.rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["Kimi K3", "Kimi K3", "Kimi K9"]);
}

#[test]
fn q4_resolve_takes_an_id_first_then_a_name() {
    let kimi = list("kimi", Some(&["kimi-k3", "kimi-k9", "kimi-k2.6"]), &[], &[]);
    let kimi_p = provider("kimi");
    let ok = |arg: &str| resolve(kimi_p, &kimi.rows, arg);
    assert_eq!(ok("kimi-k3"), Ok("kimi-k3".to_owned()));
    assert_eq!(
        ok("kimi-k7"),
        Ok("kimi-k7".to_owned()),
        "any id the lane claims"
    );
    assert_eq!(ok("kimi-k3[1m]"), Ok("kimi-k3[1m]".to_owned()));
    assert_eq!(ok("Kimi K3"), Ok("kimi-k3".to_owned()));
    assert_eq!(
        ok("kimi k9"),
        Ok("kimi-k9".to_owned()),
        "a new model's name"
    );
    assert_eq!(ok("  KIMI K2.6 "), Ok("kimi-k2.6".to_owned()));
    assert_eq!(ok("Kimi K4"), Err(Unresolved::NoMatch));
    assert_eq!(ok("kimi-../x"), Err(Unresolved::NoMatch));
    assert_eq!(ok("glm-5.4"), Err(Unresolved::NoMatch), "another lane's id");

    let zai = list("zai", Some(&["glm-5.3-flash", "glm-5.4"]), &[], &[]);
    assert_eq!(
        resolve(provider("zai"), &zai.rows, "glm 5.3 flash"),
        Ok("glm-5.3-flash".to_owned())
    );

    let clash = list("kimi", Some(&["kimi-k3", "kimi-K3"]), &[], &[]);
    assert_eq!(
        resolve(kimi_p, &clash.rows, "kimi k3"),
        Err(Unresolved::Ambiguous(strings(&["kimi-k3", "kimi-K3"])))
    );
    assert_eq!(
        resolve(kimi_p, &clash.rows, "Kimi K3 (kimi-K3)"),
        Ok("kimi-K3".to_owned()),
        "the shown name with its id"
    );
    assert_eq!(
        resolve(kimi_p, &clash.rows, "kimi-K3"),
        Ok("kimi-K3".to_owned()),
        "an id wins over a name"
    );
}

#[test]
fn q4_models_for_drops_an_id_that_is_not_plain() {
    let chosen = strings(&["kimi-k3", "kimi-/../../x", "kimi-k9"]);
    let ids: Vec<String> = models_for(provider("kimi"), Some(&chosen))
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(ids, ["kimi-k3", "kimi-k9"]);
}

#[test]
fn c01_every_builtin_id_and_claude_id_is_plain() {
    for p in providers() {
        for m in p.builtin {
            assert!(
                plain_id(m.id),
                "{}: built-in id {:?} is not plain",
                p.id,
                m.id
            );
            if let Some(claude_id) = m.claude_id {
                assert!(
                    plain_id(claude_id),
                    "{}: claude_id {:?} of {:?} is not plain",
                    p.id,
                    claude_id,
                    m.id
                );
            }
        }
    }
}
