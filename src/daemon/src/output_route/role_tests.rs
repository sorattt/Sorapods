//! Simulate both independent and linked Windows render roles.

use super::*;
use std::cell::{Cell, RefCell};
use windows::Win32::Media::Audio::{eConsole as CONSOLE, eMultimedia as MEDIA};

const FROM: &str = "speakers";
const TO: &str = "airpods";
const THIRD: &str = "headset";

type Log = RefCell<Vec<(String, ERole)>>;

/// A tiny model of the Windows role table.
struct Roles {
    console: RefCell<Option<String>>,
    multimedia: RefCell<Option<String>>,
}

impl Roles {
    fn both(dev: &str) -> Self {
        Self {
            console: RefCell::new(Some(dev.to_owned())),
            multimedia: RefCell::new(Some(dev.to_owned())),
        }
    }

    fn get(&self, role: ERole) -> Option<String> {
        match role {
            CONSOLE => self.console.borrow().clone(),
            MEDIA => self.multimedia.borrow().clone(),
            _ => None,
        }
    }

    fn set(&self, role: ERole, dev: &str) {
        match role {
            CONSOLE => *self.console.borrow_mut() = Some(dev.to_owned()),
            MEDIA => *self.multimedia.borrow_mut() = Some(dev.to_owned()),
            _ => {}
        }
    }
}

fn writes(log: &Log) -> usize {
    log.borrow().len()
}

fn wrote(log: &Log, dev: &str, role: ERole) -> bool {
    log.borrow().iter().any(|(d, r)| d == dev && *r == role)
}

#[test]
fn first_write_is_console_and_linked_roles_need_one_write() {
    let roles = Roles::both(FROM);
    let log: Log = RefCell::new(Vec::new());

    let ok = apply_roles(
        FROM,
        TO,
        |role| roles.get(role),
        |dev, role| {
            log.borrow_mut().push((dev.to_owned(), role));
            roles.set(role, dev);
            // Windows mirrors a console change onto the multimedia role.
            if role == eConsole {
                roles.set(eMultimedia, dev);
            }
            true
        },
    );

    assert!(ok, "the mirrored switch must report success");
    assert_eq!(
        writes(&log),
        1,
        "the system linked both roles, so one write is enough"
    );
    assert_eq!(
        log.borrow()[0],
        (TO.to_owned(), eConsole),
        "the first write targets eConsole"
    );
    assert!(
        !wrote(&log, TO, eMultimedia),
        "no extra multimedia write when it followed automatically"
    );
    assert_eq!(roles.get(eConsole), Some(TO.to_owned()));
    assert_eq!(roles.get(eMultimedia), Some(TO.to_owned()));
}

#[test]
fn unlinked_roles_get_the_extra_multimedia_write() {
    let roles = Roles::both(FROM);
    let log: Log = RefCell::new(Vec::new());

    let ok = apply_roles(
        FROM,
        TO,
        |role| roles.get(role),
        |dev, role| {
            log.borrow_mut().push((dev.to_owned(), role));
            roles.set(role, dev);
            true
        },
    );

    assert!(ok, "both writes succeeded");
    assert_eq!(writes(&log), 2, "no mirroring means a second write");
    assert_eq!(log.borrow()[0], (TO.to_owned(), eConsole));
    assert_eq!(log.borrow()[1], (TO.to_owned(), eMultimedia));
    assert_eq!(roles.get(eConsole), Some(TO.to_owned()));
    assert_eq!(roles.get(eMultimedia), Some(TO.to_owned()));
}

#[test]
fn failed_second_write_rolls_console_back_when_still_untouched() {
    let roles = Roles::both(FROM);
    let log: Log = RefCell::new(Vec::new());

    let ok = apply_roles(
        FROM,
        TO,
        |role| roles.get(role),
        |dev, role| {
            log.borrow_mut().push((dev.to_owned(), role));
            if role == eMultimedia {
                // Multimedia refuses the switch and stays on `from`.
                return false;
            }
            roles.set(role, dev);
            true
        },
    );

    assert!(!ok, "a failed multimedia write must fail the switch");
    assert_eq!(writes(&log), 3, "console, multimedia, then one rollback");
    assert_eq!(
        log.borrow()[2],
        (FROM.to_owned(), eConsole),
        "the rollback restores eConsole to the original device"
    );
    assert_eq!(
        roles.get(eConsole),
        Some(FROM.to_owned()),
        "eConsole is back on the original device"
    );
    assert_eq!(roles.get(eMultimedia), Some(FROM.to_owned()));
}

#[test]
fn user_third_device_choice_after_first_write_is_kept() {
    let roles = Roles::both(FROM);
    let log: Log = RefCell::new(Vec::new());
    let user_changed = Cell::new(false);

    let ok = apply_roles(
        FROM,
        TO,
        |role| roles.get(role),
        |dev, role| {
            log.borrow_mut().push((dev.to_owned(), role));
            // Right after the console write the user re-selects a third device
            // for the multimedia role.
            if role == eConsole && dev == TO && !user_changed.get() {
                roles.set(eConsole, dev);
                roles.set(eMultimedia, THIRD);
                user_changed.set(true);
                return true;
            }
            roles.set(role, dev);
            true
        },
    );

    assert!(!ok);
    assert_eq!(writes(&log), 1);
    assert!(
        user_changed.get(),
        "the console write happened before the user picked the third device"
    );
    assert_eq!(
        roles.get(eMultimedia),
        Some(THIRD.to_owned()),
        "the user's third device must stay selected"
    );
    assert!(
        !wrote(&log, TO, eMultimedia),
        "the second role must not be forced back onto `to`"
    );
    assert!(
        !log.borrow().iter().any(|(d, _)| d == THIRD),
        "the third device is never written as a target"
    );
}

#[test]
fn failed_first_write_stops_before_multimedia() {
    let roles = Roles::both(FROM);
    let log: Log = RefCell::new(Vec::new());

    let ok = apply_roles(
        FROM,
        TO,
        |role| roles.get(role),
        |dev, role| {
            log.borrow_mut().push((dev.to_owned(), role));
            role != eConsole
        },
    );

    assert!(!ok);
    assert_eq!(writes(&log), 1, "a failed console write ends the attempt");
    assert_eq!(log.borrow()[0], (TO.to_owned(), eConsole));
    assert_eq!(roles.get(eConsole), Some(FROM.to_owned()));
    assert_eq!(roles.get(eMultimedia), Some(FROM.to_owned()));
}

#[test]
fn no_changes_when_already_switched_or_role_missing() {
    assert!(apply_roles(
        FROM,
        TO,
        |_| Some(TO.to_owned()),
        |_, _| panic!("duplicate write")
    ));
    assert!(!apply_roles(
        FROM,
        TO,
        |role| (role == eConsole).then(|| FROM.to_owned()),
        |_, _| panic!("missing default")
    ));
}
