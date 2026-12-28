use super::*;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use windows_registry::{CURRENT_USER, Key, LOCAL_MACHINE};
type Strings = BTreeMap<String, String>;
struct Previous {
    at: Instant,
    registry: Strings,
}
static PREVIOUS: Mutex<Option<Previous>> = Mutex::new(None);

fn registry(key: &Key, path: &str) -> Strings {
    let Ok(key) = key.open(path) else {
        return Strings::new();
    };
    let Ok(values) = key.values() else {
        return Strings::new();
    };
    values
        .filter(|(k, _)| !sensitive(k))
        .filter_map(|(k, v)| {
            let s = String::try_from(v).ok()?;
            (!s.contains('\0') && !k.contains('=')).then(|| (k.to_uppercase(), s))
        })
        .collect()
}
fn expand(value: &str, reference: &Strings) -> String {
    let mut text = value.to_owned();
    for _ in 0..10 {
        let mut result = String::new();
        let mut rest = text.as_str();
        while let Some((before, tail)) = rest.split_once('%') {
            let Some((name, after)) = tail.split_once('%') else {
                break;
            };
            result.push_str(before);
            if let Some(v) = reference.get(&name.to_uppercase()) {
                if result.len() + v.len() > 32767 {
                    return value.to_owned();
                }
                result.push_str(v);
            } else {
                result.push('%');
                result.push_str(name);
                result.push('%');
            }
            rest = after;
        }
        result.push_str(rest);
        if result == text || result.len() > 32767 {
            break;
        }
        text = result;
    }
    text
}
pub(super) fn update(snapshot: &watch::Sender<Snapshot>) {
    let mut next = (*snapshot.borrow().values).clone();
    if refresh(&mut next) {
        snapshot.send_replace(Snapshot {
            values: Arc::new(next),
            ready: true,
        });
    }
}
pub(super) fn refresh(vars: &mut Environment) -> bool {
    let mut previous = PREVIOUS.lock().unwrap_or_else(|e| e.into_inner());
    if previous
        .as_ref()
        .is_some_and(|p| p.at.elapsed() < Duration::from_secs(2))
    {
        return false;
    }
    let mut machine = registry(
        LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
    );
    let mut user = registry(CURRENT_USER, "Environment");
    let path = [machine.remove("PATH"), user.remove("PATH")];
    machine.extend(user);
    let mut refs = vars
        .iter()
        .map(|(k, v)| {
            (
                k.to_string_lossy().to_uppercase(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect::<Strings>();
    refs.extend(machine.clone());
    let resolved = machine
        .into_iter()
        .map(|(k, v)| (k, expand(&v, &refs)))
        .collect::<Strings>();
    for (name, value) in &resolved {
        let changed = previous
            .as_ref()
            .is_some_and(|old| old.registry.get(name) != Some(value));
        let key = vars
            .keys()
            .find(|k| k.eq_ignore_ascii_case(OsStr::new(name)))
            .cloned()
            .unwrap_or_else(|| name.into());
        if changed || vars.get(&key).is_none_or(|s| s.is_empty()) {
            vars.insert(key, value.into());
        }
    }
    refs.extend(resolved.clone());
    let wanted = path
        .into_iter()
        .flatten()
        .map(|v| expand(&v, &refs))
        .collect::<Vec<_>>()
        .join(";");
    if !wanted.is_empty() {
        let key = vars
            .keys()
            .find(|k| k.eq_ignore_ascii_case(OsStr::new("PATH")))
            .cloned()
            .unwrap_or_else(|| "PATH".into());
        let current = vars.get(&key).cloned().unwrap_or_default();
        if let Some(path) = merge_path(&current, OsStr::new(&wanted), vec![]) {
            vars.insert(key, path);
        }
    }
    *previous = Some(Previous {
        at: Instant::now(),
        registry: resolved,
    });
    true
}
