use rust_ssh::ssh::alt_screen::AltScreenTracker;

fn feed(tracker: &mut AltScreenTracker, text: &str) {
    tracker.feed(text.as_bytes());
}

#[test]
fn tracks_common_alternate_screen_sequences() {
    let mut tracker = AltScreenTracker::new();
    assert!(!tracker.active());

    feed(&mut tracker, "\x1b[?1049h");
    assert!(tracker.active());

    feed(&mut tracker, "\x1b[?1049l");
    assert!(!tracker.active());

    feed(&mut tracker, "\x1b[?47h");
    assert!(tracker.active());

    feed(&mut tracker, "\x1b[?1047l");
    assert!(!tracker.active());
}

#[test]
fn handles_sequences_split_across_chunks() {
    let mut tracker = AltScreenTracker::new();
    feed(&mut tracker, "output\x1b[?10");
    assert!(!tracker.active());

    feed(&mut tracker, "49hmore");
    assert!(tracker.active());

    feed(&mut tracker, "\x1b[?1049");
    feed(&mut tracker, "l");
    assert!(!tracker.active());
}

#[test]
fn handles_split_across_many_small_chunks() {
    let mut tracker = AltScreenTracker::new();
    for byte in b"prefix\x1b[?1049;25hsuffix" {
        tracker.feed(&[*byte]);
    }
    assert!(tracker.active());
    for byte in b"\x1b[?25;1049l" {
        tracker.feed(&[*byte]);
    }
    assert!(!tracker.active());
}

#[test]
fn supports_combined_private_modes() {
    let mut tracker = AltScreenTracker::new();
    feed(&mut tracker, "\x1b[?1049;25h");
    assert!(tracker.active());

    feed(&mut tracker, "\x1b[?25;1049l");
    assert!(!tracker.active());

    feed(&mut tracker, "\x1b[?25;1047;2004h");
    assert!(tracker.active());
}

#[test]
fn ignores_cursor_save_mode_1048_and_unrelated_sequences() {
    let mut tracker = AltScreenTracker::new();
    feed(&mut tracker, "\x1b[?1048h");
    assert!(!tracker.active());

    feed(&mut tracker, "\x1b[?2004h");
    assert!(!tracker.active());

    feed(&mut tracker, "\x1b[?1049h");
    feed(&mut tracker, "\x1b[?1048l");
    assert!(
        tracker.active(),
        "1048l must not leave the alternate screen"
    );
}

#[test]
fn uses_the_last_matching_sequence_in_a_chunk() {
    let mut tracker = AltScreenTracker::new();
    feed(&mut tracker, "\x1b[?1049h then \x1b[?1049l");
    assert!(!tracker.active());

    feed(&mut tracker, "\x1b[?1049l then \x1b[?1049h");
    assert!(tracker.active());
}

#[test]
fn reset_clears_buffered_tail_and_state() {
    let mut tracker = AltScreenTracker::new();
    feed(&mut tracker, "\x1b[?1049h");
    feed(&mut tracker, "trailing\x1b[?10");
    tracker.reset();

    assert!(!tracker.active());
    // A stale tail would make this premature chunk switch mode.
    feed(&mut tracker, "49h");
    assert!(!tracker.active());
}

#[test]
fn ignores_incomplete_or_malformed_sequences() {
    let mut tracker = AltScreenTracker::new();
    feed(&mut tracker, "\x1b[?1049x");
    assert!(!tracker.active());
    feed(&mut tracker, "\x1b[?abc1049h");
    assert!(!tracker.active());
    feed(&mut tracker, "\x1b[?1049h");
    assert!(tracker.active());
    // Partial sequence at end of chunk, completed later.
    feed(&mut tracker, "\x1b[?");
    feed(&mut tracker, "47l");
    assert!(!tracker.active());
}
