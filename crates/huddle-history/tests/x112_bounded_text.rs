use huddle_history::{Hash, StoredPart, StoredText, TextStore, text_path};
use huddle_testkit::temp_home::TempHome;

fn hash(byte: u8) -> Hash {
    [byte; 32]
}

fn store_with(parts: Vec<(Hash, Vec<u8>)>, messages: Vec<Hash>) -> (TempHome, TextStore) {
    let home = TempHome::new();
    let path = text_path(home.root());
    let mut store = TextStore::open(&path).expect("open");
    store
        .put(&StoredText {
            capture: 1,
            at_ms: 9,
            messages,
            parts: parts
                .into_iter()
                .map(|(hash, body)| (hash, StoredPart::plain(body)))
                .collect(),
            ..StoredText::default()
        })
        .expect("put");
    (home, store)
}

#[test]
fn x112_a_part_over_the_cap_is_cut_with_its_full_length() {
    let (_home, store) = store_with(vec![(hash(1), vec![b'a'; 5000])], vec![hash(1)]);
    let text = store
        .get_bounded(1, 1000, 10_000, &|_, _, _| None)
        .expect("read")
        .expect("text");
    let part = &text.messages[0];
    assert_eq!(part.bytes.len(), 1000);
    assert_eq!(part.len, 5000);
    assert!(part.cut());
    assert_eq!(text.at_ms, 9);
}

#[test]
fn x112_a_cut_never_splits_a_character() {
    // Each "é" is two bytes; a cap of 5 lands inside the third one.
    let (_home, store) = store_with(vec![(hash(1), "éééé".as_bytes().to_vec())], vec![hash(1)]);
    let text = store
        .get_bounded(1, 5, 100, &|_, _, _| None)
        .expect("read")
        .expect("text");
    let part = &text.messages[0];
    assert_eq!(std::str::from_utf8(&part.bytes), Ok("éé"));
    assert_eq!(part.len, 8);
    assert!(part.cut());
}

#[test]
fn x112_parts_past_the_total_are_not_selected() {
    let (_home, store) = store_with(
        vec![
            (hash(1), vec![b'a'; 600]),
            (hash(2), vec![b'b'; 600]),
            (hash(3), vec![b'c'; 600]),
        ],
        vec![hash(1), hash(2), hash(3)],
    );
    let text = store
        .get_bounded(1, 600, 900, &|_, _, _| None)
        .expect("read")
        .expect("text");
    let sizes: Vec<usize> = text.messages.iter().map(|p| p.bytes.len()).collect();
    assert_eq!(sizes, vec![600, 300, 0]);
    assert!(text.messages.iter().all(|p| p.len == 600));
    assert!(
        text.messages
            .iter()
            .all(|p| p.cut() == (p.bytes.len() < 600))
    );
}

#[test]
fn x112_a_small_part_is_whole_and_not_cut() {
    let (_home, store) = store_with(vec![(hash(1), b"hi".to_vec())], vec![hash(1)]);
    let text = store
        .get_bounded(1, 1000, 1000, &|_, _, _| None)
        .expect("read")
        .expect("text");
    assert_eq!(text.messages[0].bytes, b"hi");
    assert!(!text.messages[0].cut());
    assert!(
        store
            .get_bounded(2, 10, 10, &|_, _, _| None)
            .expect("read")
            .is_none()
    );
}
