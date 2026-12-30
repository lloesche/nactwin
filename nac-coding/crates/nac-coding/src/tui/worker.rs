//! Works with the unit for the text interface.

use std::path::Path;
use std::sync::mpsc::{Receiver, Sender};

use nac_coding_link::Zones;

use crate::layout::Layout;
use crate::message::{Message, Result};
use crate::plan::Plan;
use crate::session::{Changed, Outcome, Permissions, Prepared, Progress, Session};
use crate::ssh::{self, Address, Connection};
use crate::text;

#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    Connect(Address),
    /// Compares a change with the unit's flash, for the user to confirm it.
    Prepare(Plan),
    /// Makes the change that was prepared last.
    Apply,
}

#[derive(Debug)]
pub enum News {
    Connected {
        layout: Layout,
        zones: Zones,
    },
    Progress {
        text: String,
        percent: Option<u16>,
    },
    /// The change can be made once it is confirmed, which has to show these dangers.
    Prepared {
        dangers: Vec<String>,
    },
    Changed {
        zones: Zones,
        changed: Changed,
    },
    /// The connection was lost during the change.
    Unknown {
        problem: String,
    },
    /// It didn't work. The coding is there if the unit can still be asked.
    Failed {
        problem: String,
        zones: Option<Zones>,
    },
}

/// Does what is requested until nobody requests or listens any more.
pub fn run(
    requests: &Receiver<Request>,
    news: &Sender<News>,
    permissions: Permissions,
    backups: &Path,
) {
    let mut report = |progress: Progress| {
        let percent = match progress {
            Progress::Flash(done) => Some(done * 100 / nac_coding_link::FLASH_LEN),
            _ => None,
        };
        let percent = percent.and_then(|percent| u16::try_from(percent).ok());
        let _ = news.send(News::Progress { text: text::progress(&progress), percent });
    };
    let unprepared = || Message::new("nothing was prepared, so nothing was changed");
    let mut session: Option<Session<Connection>> = None;
    let mut prepared: Option<Prepared> = None;
    for request in requests {
        let result = match (request, &mut session) {
            (Request::Connect(address), _) => {
                // The old connection ends before the new one begins.
                (session, prepared) = (None, None);
                open(&address, permissions, backups).map(|opened| {
                    let session = session.insert(opened);
                    let (layout, zones) = (session.layout().clone(), session.zones().clone());
                    News::Connected { layout, zones }
                })
            }
            (Request::Prepare(plan), Some(session)) => {
                // An earlier one wasn't confirmed.
                prepared = None;
                session.prepare(plan, &mut report).map(|change| {
                    let dangers = change.dangers().to_vec();
                    prepared = Some(change);
                    News::Prepared { dangers }
                })
            }
            (Request::Apply, Some(session)) => {
                let change = prepared.take().ok_or_else(unprepared);
                let outcome = change.and_then(|change| session.apply(change, &mut report));
                outcome.map(|outcome| match outcome {
                    Outcome::Changed(changed) => {
                        News::Changed { zones: session.zones().clone(), changed }
                    }
                    Outcome::Unknown(problem) => News::Unknown { problem: problem.to_string() },
                })
            }
            (Request::Prepare(_) | Request::Apply, None) => Err(unprepared()),
        };
        let news_of_it = result.unwrap_or_else(|problem| {
            let zones = session.as_mut().and_then(|session| {
                session.refresh().ok()?;
                Some(session.zones().clone())
            });
            News::Failed { problem: problem.to_string(), zones }
        });
        if news.send(news_of_it).is_err() {
            return;
        }
    }
}

fn open<'a>(
    address: &Address,
    permissions: Permissions,
    backups: &'a Path,
) -> Result<Session<'a, Connection>> {
    Session::open(ssh::connect(address)?, permissions, backups)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn requests_without_a_unit_are_answered() {
        let (requests, from_app) = mpsc::channel();
        let (to_app, news) = mpsc::channel();
        requests.send(Request::Prepare(Plan::default())).unwrap();
        requests.send(Request::Apply).unwrap();
        drop(requests);
        run(&from_app, &to_app, Permissions { dangerous: false, no_backup: false }, "".as_ref());
        drop(to_app);
        let news: Vec<_> = news.iter().collect();
        assert_eq!(news.len(), 2);
        for news in news {
            let News::Failed { problem, zones: None } = news else { panic!("{news:?}") };
            assert!(problem.contains("nothing was changed"), "{problem}");
        }
    }
}
