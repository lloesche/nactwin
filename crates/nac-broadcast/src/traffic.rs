//! Traffic programmes and their simulated ALERT-C messages.

use nac_dirana::rds::{Direction, Programme, Traffic};

/// Hamburg NDR 2, Billwerder-Moorfleet.
const NDR_2_HAMBURG: u16 = 0xd582;
/// Fixed closure from Waltershof through the Elbtunnel to Othmarschen.
/// German table 1; `docs/broadcast.md` (Simulated traffic) names the location source.
const A7_CLOSED: Traffic = match Traffic::new(401, 12377, 2, Direction::Positive) {
    Ok(message) => message,
    Err(_) => panic!("invalid A7 closure"),
};

/// Adds the station's announcement flag and traffic message.
pub(crate) fn apply(programme: &mut Programme) {
    if programme.pi == NDR_2_HAMBURG {
        programme.tp = true;
        programme.traffic = Some(A7_CLOSED);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_hamburg_edition_of_ndr_2_reports_the_closure() {
        let mut hamburg = Programme::new(0xd582, 0, "NDR 2", "");
        let mut other = Programme::new(0xd382, 0, "NDR 2", "");
        apply(&mut hamburg);
        apply(&mut other);
        assert!(hamburg.tp);
        assert_eq!(hamburg.traffic, Some(A7_CLOSED));
        assert!(!other.tp);
        assert_eq!(other.traffic, None);
    }
}
