//! Pure tab navigation helpers.

pub fn tab_id_at(ids: &[String], index: usize) -> Option<String> {
    ids.get(index).cloned()
}

/// Next tab, wrapping around. Returns `None` for an empty list.
pub fn next_tab_id(ids: &[String], current_id: Option<&str>) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    let current_index = current_id
        .and_then(|id| ids.iter().position(|candidate| candidate == id))
        .map(|i| i as isize)
        .unwrap_or(-1);
    let next = (current_index + 1).rem_euclid(ids.len() as isize) as usize;
    Some(ids[next].clone())
}

/// Previous tab, wrapping to the last entry from the first (or from none).
pub fn previous_tab_id(ids: &[String], current_id: Option<&str>) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    let current_index = current_id
        .and_then(|id| ids.iter().position(|candidate| candidate == id))
        .map(|i| i as isize)
        .unwrap_or(-1);
    let previous = if current_index <= 0 {
        ids.len() as isize - 1
    } else {
        current_index - 1
    };
    Some(ids[previous as usize].clone())
}

/// Convert a signed index (e.g. from a negative delta) into a bounds-checked id.
pub fn tab_id_at_signed(ids: &[String], index: isize) -> Option<String> {
    if index < 0 {
        return None;
    }
    tab_id_at(ids, index as usize)
}
