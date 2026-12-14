use super::*;

#[test]
fn carlife_media_keys_use_upstream_catplay_reports() {
    assert_eq!(key_report(PanelCommand::Prev), Some((MEDIA_UUID, vec![5])));
    assert_eq!(key_report(PanelCommand::Next), Some((MEDIA_UUID, vec![4])));
    assert_eq!(key_report(PanelCommand::Play), Some((MEDIA_UUID, vec![1])));
    assert_eq!(key_report(PanelCommand::Pause), Some((MEDIA_UUID, vec![2])));
    assert!(key_report(PanelCommand::KeyFrame).is_none());
}

#[test]
fn home_back_select_and_directions_have_matching_declared_hid_devices() {
    assert_eq!(key_report(PanelCommand::Home), Some((KNOB_UUID, vec![2, 0, 0, 0])));
    assert_eq!(key_report(PanelCommand::Back), Some((KNOB_UUID, vec![4, 0, 0, 0])));
    assert_eq!(key_report(PanelCommand::Select), Some((KNOB_UUID, vec![1, 0, 0, 0])));
    assert_eq!(key_report(PanelCommand::Left), Some((KNOB_UUID, vec![0, 255, 0, 0])));
    let hid = devices();
    assert_eq!(hid.len(), 3);
    assert_eq!(hid[1].hid_descriptor.as_ref(), MediaButtonsReport::descriptor());
    assert_eq!(hid[2].hid_descriptor.as_ref(), KnobReport::descriptor());
}

#[test]
fn coalesce_only_adjacent_moves_of_the_same_contacts_and_evict_move_before_an_edge() {
    let touch = |points: &[(u8, Phase)], x| {
        Event::Touch(
            points
                .iter()
                .map(|&(id, phase)| Contact { id, x, y: 10, phase })
                .collect(),
        )
    };
    let mut pending = Pending::default();
    let down = touch(&[(0, Phase::Down)], 1);
    let moved = touch(&[(0, Phase::Move)], 3);
    let key = Event::Key { code: PanelCommand::Prev };
    let second = touch(&[(0, Phase::Move), (1, Phase::Down)], 5);
    let both = touch(&[(0, Phase::Move), (1, Phase::Move)], 6);
    for event in [
        down.clone(),
        touch(&[(0, Phase::Move)], 2),
        moved.clone(),
        key.clone(),
        moved.clone(),
        second.clone(),
        both.clone(),
    ] {
        pending.push(event);
    }
    assert_eq!(pending.events, [down.clone(), moved.clone(), key.clone(), moved, second, both]);
    for _ in pending.events.len()..CAPACITY {
        pending.push(key.clone());
    }
    let cancel = touch(&[(0, Phase::Cancel), (1, Phase::Cancel)], 9);
    pending.push(cancel.clone());
    assert_eq!(pending.events.len(), CAPACITY);
    assert_eq!(pending.events.front(), Some(&down));
    assert_eq!(pending.events.get(1), Some(&key));
    assert_eq!(pending.events.back(), Some(&cancel));
    assert!(!pending.touching);
}
