//! What Windows has set for one iPhone: what the setup for CarPlay changes there, and how it goes
//! back.
//!
//! Windows' driver for devices with several functions (`usbccgp`) selects the configuration whose
//! index the iPhone's registry key names. The setup has it select the one with the multiplexor
//! ([`Settings::apply`]), takes Apple's filter driver off, which selects configurations itself, and
//! lets the users at this PC set the index. For the moment in which the iPhone goes into its CarPlay
//! mode, the index is that of the configuration with CarPlay's network ([`Settings::arm`]). It must
//! not stay so: Windows can't start an iPhone that doesn't have the configuration the index names.
//!
//! What was there before is saved in a key of its own below the iPhone's, before anything is
//! changed. It is there for as long as the setup is.

use std::io;

use super::registry::{Key, Value};

/// The index of the configuration with everything CarPlay needs, once the iPhone has it, and the
/// configuration's value.
const CARPLAY_INDEX: u32 = 5;
pub(super) const CARPLAY_CONFIGURATION: u8 = CARPLAY_INDEX as u8 + 1;

/// The values `usbccgp` reads: the index of the configuration to select, counted from 0, and of the
/// one to try if that fails.
const INDEX: &str = "OriginalConfigurationValue";
const OTHER_INDEX: &str = "AltConfigurationValue";

const APPLES_FILTER: &str = "AppleLowerFilter";

/// The key with what was there before, and its values besides those of the same name.
const SAVED: &str = "nactwin";
const FILTERS: &str = "LowerFilters";
const ACCESS: &str = "Access";
/// The index the setup selects ordinarily.
const ORDINARY_INDEX: &str = "OrdinaryConfiguration";
/// Set once all of the above is saved, and once the whole setup has worked.
const IS_SAVED: &str = "Saved";
const IS_COMPLETE: &str = "Complete";

/// Whoever is logged on at this PC may set the key's values (access right 2), not those of the keys
/// below it.
const USERS_SET_VALUES: &str = "(A;;0x2;;;IU)";

/// How far an iPhone is set up for CarPlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    NotSetUp,
    Ready,
    /// The setup or its undoing didn't end, or something has changed the settings since.
    Unfinished,
}

/// The drivers below the iPhone's own, which aren't among its key's values.
pub(super) trait Filters: Send + Sync {
    fn get(&self) -> io::Result<Vec<String>>;
    fn set(&self, filters: &[String]) -> io::Result<()>;
}

/// The settings of one iPhone.
pub(super) struct Settings {
    parameters: Key,
    filters: Box<dyn Filters>,
}

impl Settings {
    /// Those in `parameters`, the iPhone's `Device Parameters`, and its `filters`.
    pub fn new(parameters: Key, filters: impl Filters + 'static) -> Self {
        Self { parameters, filters: Box::new(filters) }
    }

    fn saved(&self) -> Key {
        self.parameters.child(SAVED)
    }

    /// Whether the settings from before the setup are kept, so that it can be undone.
    fn is_saved(&self) -> io::Result<bool> {
        Ok(self.saved().get(IS_SAVED)?.is_some())
    }

    pub fn state(&self) -> io::Result<State> {
        if !self.is_saved()? {
            return Ok(State::NotSetUp);
        }
        // It can be undone, whatever is wrong with the rest.
        let is_ready = self.is_ready().unwrap_or_else(|err| {
            log::debug!("iPhone: its settings can't be read: {err}");
            false
        });
        Ok(if is_ready { State::Ready } else { State::Unfinished })
    }

    fn is_ready(&self) -> io::Result<bool> {
        let index = number(&self.parameters, INDEX)?;
        Ok(self.saved().get(IS_COMPLETE)?.is_some()
            && (index == Some(CARPLAY_INDEX) || index == number(&self.saved(), ORDINARY_INDEX)?)
            && !self.filters.get()?.iter().any(|filter| is_apples(filter)))
    }

    /// Saves the settings and changes them: Windows selects the configuration at `ordinary_index`
    /// when it next starts the iPhone.
    pub fn apply(&self, ordinary_index: u32) -> io::Result<()> {
        if self.is_saved()? {
            return Err(io::Error::other("it is set up already"));
        }
        let (filters, access) = (self.filters.get()?, self.parameters.access()?);
        let saved = self.saved();
        // One that was never completed says nothing.
        saved.delete()?;
        saved.create()?;
        for name in [INDEX, OTHER_INDEX] {
            saved.set(name, self.parameters.get(name)?.as_ref())?;
        }
        saved.set(FILTERS, Some(&Value::list(&filters)))?;
        saved.set(ACCESS, Some(&Value::text(&access)))?;
        saved.set(ORDINARY_INDEX, Some(&Value::number(ordinary_index)))?;
        saved.set(IS_SAVED, Some(&Value::number(1)))?;
        saved.flush()?;

        // First of all: it lets the app put the index back, which is the setting that can keep the
        // iPhone from starting.
        self.parameters.set_access(&format!("{access}{USERS_SET_VALUES}"))?;
        self.parameters.set(OTHER_INDEX, Some(&Value::number(0)))?;
        self.parameters.set(INDEX, Some(&Value::number(ordinary_index)))?;
        let others: Vec<_> = filters.into_iter().filter(|filter| !is_apples(filter)).collect();
        self.filters.set(&others)
    }

    /// Says that the setup has worked as a whole.
    pub fn complete(&self) -> io::Result<()> {
        self.saved().set(IS_COMPLETE, Some(&Value::number(1)))
    }

    /// Has Windows select CarPlay's configuration until the guard is dropped.
    pub fn arm(&self) -> io::Result<Armed> {
        let index = number(&self.saved(), ORDINARY_INDEX)?
            .ok_or_else(|| io::Error::other("the iPhone isn't set up"))?;
        let armed = Armed { parameters: self.parameters.clone(), index };
        self.parameters.set(INDEX, Some(&Value::number(CARPLAY_INDEX)))?;
        Ok(armed)
    }

    /// Puts the index back that a crash has left as [`Self::arm`] set it. Returns whether it had to.
    pub fn disarm(&self) -> io::Result<bool> {
        if number(&self.parameters, INDEX)? != Some(CARPLAY_INDEX) {
            return Ok(false);
        }
        let Some(index) = number(&self.saved(), ORDINARY_INDEX)? else { return Ok(false) };
        self.parameters.set(INDEX, Some(&Value::number(index)))?;
        Ok(true)
    }

    /// Puts all settings back as they were saved. Only what differs is written, so that a setting
    /// that can't be changed, and never was, is no obstacle; what was written is checked by reading
    /// it again. One that fails doesn't keep the others from it. What was saved stays, for another
    /// try.
    pub fn restore(&self) -> Result<(), String> {
        if !self.is_saved().map_err(|err| err.to_string())? {
            return Err("nothing is saved to put back".into());
        }
        let saved = self.saved();
        let value = |name: &'static str| {
            let before = saved.get(name)?;
            put_back(
                || Ok(self.parameters.get(name)? == before),
                || self.parameters.set(name, before.as_ref()),
            )
        };
        let filters = || {
            let before = strings(&saved, FILTERS)?;
            put_back(|| Ok(self.filters.get()? == before), || self.filters.set(&before))
        };
        let access = || {
            let before = strings(&saved, ACCESS)?.concat();
            // Windows doesn't give an access list back as it was written: it changes the list's
            // flags and the way rights are written. What counts is that our entry is gone.
            let entries = users_entries(&before);
            put_back(
                || Ok(users_entries(&self.parameters.access()?) <= entries),
                || self.parameters.set_access(&before),
            )
        };
        let results: [(_, io::Result<bool>); 4] = [
            (INDEX, value(INDEX)),
            (OTHER_INDEX, value(OTHER_INDEX)),
            (FILTERS, filters()),
            (ACCESS, access()),
        ];
        let failures: Vec<_> = results
            .into_iter()
            .filter_map(|(name, result)| match result {
                Ok(true) => None,
                Ok(false) => Some(format!("{name} is another than was written")),
                Err(err) => Some(format!("{name}: {err}")),
            })
            .collect();
        if failures.is_empty() { Ok(()) } else { Err(failures.join("; ")) }
    }

    /// Forgets what was saved, once it is all back.
    pub fn forget(&self) -> io::Result<()> {
        self.saved().delete()
    }
}

/// Writes a setting if it isn't back yet. Returns whether it is then.
fn put_back(
    is_back: impl Fn() -> io::Result<bool>,
    write: impl FnOnce() -> io::Result<()>,
) -> io::Result<bool> {
    if is_back()? {
        return Ok(true);
    }
    write()?;
    is_back()
}

/// How many entries of the key's own an access list has that allow whoever is logged on something,
/// as [`USERS_SET_VALUES`] does. The rights aren't compared: Windows has several ways to write them.
fn users_entries(access: &str) -> usize {
    let entries = access.split(['(', ')']);
    entries.filter(|entry| entry.starts_with("A;;") && entry.ends_with(";;;IU")).count()
}

fn is_apples(filter: &str) -> bool {
    filter.eq_ignore_ascii_case(APPLES_FILTER)
}

fn number(key: &Key, name: &str) -> io::Result<Option<u32>> {
    Ok(key.get(name)?.and_then(|value| value.as_number()))
}

fn strings(key: &Key, name: &str) -> io::Result<Vec<String>> {
    let strings = key.get(name)?.and_then(|value| value.as_strings());
    strings.ok_or_else(|| io::Error::other("what was saved is damaged"))
}

/// While it lives, Windows selects CarPlay's configuration when the iPhone comes back.
#[must_use]
pub(super) struct Armed {
    parameters: Key,
    index: u32,
}

impl Drop for Armed {
    fn drop(&mut self) {
        match self.parameters.set(INDEX, Some(&Value::number(self.index))) {
            Ok(()) => log::info!("iPhone: Windows' choice of its configuration is put back"),
            Err(err) => {
                log::error!("iPhone: Windows' choice of its configuration isn't put back: {err}");
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::process;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// An iPhone's settings in a scratch key of the user's, deleted at the end.
    pub struct Scratch(Key);

    /// The filters as a value of that key.
    struct FilterValue(Key);

    impl Filters for FilterValue {
        fn get(&self) -> io::Result<Vec<String>> {
            Ok(self.0.get(FILTERS)?.and_then(|value| value.as_strings()).unwrap_or_default())
        }

        fn set(&self, filters: &[String]) -> io::Result<()> {
            let value = (!filters.is_empty()).then(|| Value::list(filters));
            self.0.set(FILTERS, value.as_ref())
        }
    }

    impl Scratch {
        /// As Apple's driver package leaves an iPhone, with a filter of somebody else's besides.
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let key = Key::user(format!(r"Software\nactwin-test-{}-{number}", process::id()));
            key.create().unwrap();
            let scratch = Self(key);
            scratch.parameters().create().unwrap();
            let filters = Value::list(&["applelowerfilter", "Another"]);
            scratch.0.set(FILTERS, Some(&filters)).unwrap();
            scratch.parameters().set(INDEX, Some(&Value::number(0))).unwrap();
            scratch
        }

        pub fn parameters(&self) -> Key {
            self.0.child("Device Parameters")
        }

        pub fn settings(&self) -> Settings {
            Settings::new(self.parameters(), FilterValue(self.0.clone()))
        }

        /// Has nobody but the system change who may do what with the iPhone's key.
        pub fn lock_access(&self) {
            // All rights but that one, for the owner too, who has it otherwise.
            self.parameters().set_access("D:(A;CI;0xb003f;;;OW)(A;CI;0xb003f;;;WD)").unwrap();
        }

        pub fn index(&self) -> Option<u32> {
            number(&self.parameters(), INDEX).unwrap()
        }

        /// Everything the setup changes, to compare.
        pub fn content(&self) -> (Vec<Option<Value>>, String, Option<Value>) {
            let parameters = self.parameters();
            let values = [INDEX, OTHER_INDEX].map(|name| parameters.get(name).unwrap()).into();
            (values, parameters.access().unwrap(), self.0.get(FILTERS).unwrap())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            self.0.delete().unwrap();
        }
    }

    #[test]
    fn the_setup_changes_what_it_has_to_and_all_of_it_goes_back() {
        let scratch = Scratch::new();
        let (settings, before) = (scratch.settings(), scratch.content());
        assert_eq!(settings.state().unwrap(), State::NotSetUp);

        settings.apply(2).unwrap();
        assert_eq!(settings.state().unwrap(), State::Unfinished);
        settings.complete().unwrap();
        assert_eq!(settings.state().unwrap(), State::Ready);
        assert_eq!(
            (scratch.index(), settings.filters.get().unwrap()),
            (Some(2), vec!["Another".into()])
        );
        assert!(scratch.parameters().access().unwrap().contains(";;;IU)"));
        assert!(!scratch.parameters().child(SAVED).access().unwrap().contains(";;;IU)"));
        assert!(settings.apply(2).is_err(), "what was saved isn't overwritten");

        settings.restore().unwrap();
        assert!(settings.is_saved().unwrap());
        settings.forget().unwrap();
        assert_eq!(scratch.content(), before);
        assert_eq!(settings.state().unwrap(), State::NotSetUp);
        assert!(settings.restore().is_err());
    }

    #[test]
    fn an_access_list_that_cant_be_written_stops_the_setup_and_not_its_undoing() {
        let scratch = Scratch::new();
        scratch.lock_access();
        let (settings, before) = (scratch.settings(), scratch.content());
        assert!(settings.apply(2).is_err());
        assert_eq!(scratch.content(), before, "it comes first");
        assert_eq!(settings.state().unwrap(), State::Unfinished);
        settings.restore().unwrap();
        settings.forget().unwrap();
        assert_eq!(settings.state().unwrap(), State::NotSetUp);
    }

    #[test]
    fn an_access_list_that_windows_writes_in_another_way_is_back() {
        let scratch = Scratch::new();
        let settings = scratch.settings();
        // Other flags, and rights by a name that a key's list never has.
        let before = "D:ARAI(A;CI;GA;;;WD)(A;CI;GA;;;OW)";
        settings.apply(2).unwrap();
        scratch.parameters().child(SAVED).set(ACCESS, Some(&Value::text(before))).unwrap();
        settings.restore().unwrap();
        let after = scratch.parameters().access().unwrap();
        assert_ne!(after, before);
        assert!(!after.contains(";;;IU)"), "{after}");
    }

    #[test]
    fn only_an_entry_like_ours_counts() {
        for ours in ["D:(A;;0x2;;;IU)", "D:PAI(A;ID;KA;;;SY)(A;;DC;;;IU)(A;;KR;;;BU)"] {
            assert_eq!(users_entries(ours), 1, "{ours}");
        }
        for others in ["D:", "D:(A;ID;KR;;;IU)(D;;DC;;;IU)(A;;DC;;;BU)"] {
            assert_eq!(users_entries(others), 0, "{others}");
        }
    }

    #[test]
    fn what_cant_be_read_can_still_be_undone() {
        struct Broken;
        impl Filters for Broken {
            fn get(&self) -> io::Result<Vec<String>> {
                Err(io::Error::other("a pretended failure"))
            }

            fn set(&self, _: &[String]) -> io::Result<()> {
                unreachable!("it can't be read")
            }
        }
        let scratch = Scratch::new();
        scratch.settings().apply(2).unwrap();
        scratch.settings().complete().unwrap();
        let settings = Settings::new(scratch.parameters(), Broken);
        assert_eq!(settings.state().unwrap(), State::Unfinished);
    }

    #[test]
    fn carplays_configuration_is_selected_for_a_moment_only() {
        let scratch = Scratch::new();
        let settings = scratch.settings();
        assert!(settings.arm().is_err(), "it isn't set up");
        assert_eq!(scratch.index(), Some(0));

        settings.apply(2).unwrap();
        let armed = settings.arm().unwrap();
        assert_eq!(scratch.index(), Some(CARPLAY_INDEX));
        drop(armed);
        assert_eq!(scratch.index(), Some(2));
        assert!(!settings.disarm().unwrap());

        // The app crashes in that moment, and starts again.
        std::mem::forget(settings.arm().unwrap());
        assert!(scratch.settings().disarm().unwrap());
        assert_eq!(scratch.index(), Some(2));
    }

    #[test]
    fn an_index_that_isnt_the_setups_is_left_alone() {
        let scratch = Scratch::new();
        scratch.parameters().set(INDEX, Some(&Value::number(CARPLAY_INDEX))).unwrap();
        assert!(!scratch.settings().disarm().unwrap());
        assert_eq!(scratch.index(), Some(CARPLAY_INDEX));
    }

    #[test]
    fn a_setup_apples_filter_has_come_back_to_isnt_ready() {
        let scratch = Scratch::new();
        let settings = scratch.settings();
        settings.apply(2).unwrap();
        settings.complete().unwrap();
        settings.filters.set(&["AppleLowerFilter".into()]).unwrap();
        assert_eq!(settings.state().unwrap(), State::Unfinished);
        settings.restore().unwrap();
    }
}
