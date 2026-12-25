//! What to do with one file, given both sides and what they last agreed on.
use usync_core::protocol::Mode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Side<'a> {
    /// `None` if there is no such file.
    pub hash: Option<&'a str>,
    /// Whether it differs from what both had after the last synchronization.
    pub changed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Nothing,
    /// Both have the same content; remember that.
    Agree,
    /// Neither has it any more.
    Forget,
    Push,
    Pull,
    DeleteHere,
    DeleteThere,
    /// Different changes on both sides. Keep both.
    Conflict,
}

pub fn decide(mode: Mode, here: Side, there: Side) -> Act {
    match (here.hash, there.hash) {
        (None, None) if here.changed || there.changed => return Act::Forget,
        (None, None) => return Act::Nothing,
        (a, b) if a == b => return if here.changed || there.changed { Act::Agree } else { Act::Nothing },
        _ => {}
    }
    match mode {
        Mode::Both => match (here.changed, there.changed) {
            (true, false) if here.hash.is_some() => Act::Push,
            (true, false) => Act::DeleteThere,
            (false, true) if there.hash.is_some() => Act::Pull,
            (false, true) => Act::DeleteHere,
            // A changed file is worth more than a deleted one.
            _ if there.hash.is_none() => Act::Push,
            _ if here.hash.is_none() => Act::Pull,
            _ => Act::Conflict,
        },
        Mode::Send if here.hash.is_some() => Act::Push,
        // Deleted here and untouched there. Anything else there is not ours.
        Mode::Send if here.changed && !there.changed => Act::DeleteThere,
        Mode::Receive if there.hash.is_some() => Act::Pull,
        Mode::Receive if there.changed && !here.changed => Act::DeleteHere,
        _ => Act::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `agreed`, then the present content on each side.
    fn d(mode: Mode, agreed: Option<&str>, here: Option<&str>, there: Option<&str>) -> Act {
        decide(mode, Side { hash: here, changed: here != agreed }, Side { hash: there, changed: there != agreed })
    }

    #[test]
    fn both_ways() {
        use Act::*;
        let (a, b, c) = (Some("a"), Some("b"), Some("c"));
        for (agreed, here, there, want) in [
            (a, a, a, Nothing),
            (None, a, a, Agree),
            (b, a, a, Agree),
            (None, a, None, Push),
            (None, None, a, Pull),
            (a, b, a, Push),
            (a, a, b, Pull),
            (a, None, a, DeleteThere),
            (a, a, None, DeleteHere),
            (a, None, b, Pull),
            (a, b, None, Push),
            (a, None, None, Forget),
            (a, b, c, Conflict),
            (None, b, c, Conflict),
        ] {
            assert_eq!(d(Mode::Both, agreed, here, there), want, "{agreed:?} {here:?} {there:?}");
        }
    }

    #[test]
    fn a_side_that_lost_its_memory_deletes_nothing() {
        // Agreed here, unknown there (new disk, for example).
        let here = Side { hash: Some("a"), changed: false };
        assert_eq!(decide(Mode::Both, here, Side { hash: None, changed: false }), Act::Push);
    }

    #[test]
    fn one_way_never_changes_the_source() {
        let v = [None, Some("a"), Some("b"), Some("c")];
        for agreed in v {
            for here in v {
                for there in v {
                    let s = d(Mode::Send, agreed, here, there);
                    assert!(!matches!(s, Act::Pull | Act::DeleteHere | Act::Conflict), "{agreed:?} {here:?} {there:?}");
                    let r = d(Mode::Receive, agreed, here, there);
                    assert!(!matches!(r, Act::Push | Act::DeleteThere | Act::Conflict));
                    if let Act::DeleteThere = s {
                        assert_eq!(there, agreed, "deleted something changed there");
                    }
                }
            }
        }
    }

    /// Whatever happened, one round must lead to the same files on both sides,
    /// and no content may disappear unless someone deleted or replaced it.
    #[test]
    fn both_ways_always_ends_equal() {
        let v = [None, Some("a"), Some("b"), Some("c")];
        for agreed in v {
            for here in v {
                for there in v {
                    let (h, t) = match d(Mode::Both, agreed, here, there) {
                        Act::Push => (here, here),
                        Act::Pull => (there, there),
                        Act::DeleteHere => (None, there),
                        Act::DeleteThere => (here, None),
                        Act::Conflict => {
                            assert!(here.is_some() && there.is_some());
                            continue;
                        }
                        _ => (here, there),
                    };
                    assert_eq!(h, t);
                    for lost in [here, there] {
                        assert!(lost.is_none() || lost == h || lost == agreed, "{agreed:?} {here:?} {there:?}");
                    }
                }
            }
        }
    }
}
