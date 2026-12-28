//! What a change does: which settings get which values, and which zones are written for that.

use nac_coding_link::{ZoneChange, Zones};

use crate::layout::Layout;
use crate::review;
use crate::setting::Setting;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingChange {
    /// The setting's index in the layout.
    pub setting: usize,
    pub old: Vec<u8>,
    pub new: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub settings: Vec<SettingChange>,
    pub zones: Vec<ZoneChange>,
    /// Zones in which bits change that belong to no setting. Only a backup can have that.
    pub unnamed: Vec<u16>,
}

impl Plan {
    /// What it takes to get from the coding `old` to `new`, which have the same zones.
    pub fn between(layout: &Layout, old: &Zones, new: &Zones) -> Self {
        let settings: Vec<_> = layout
            .settings
            .iter()
            .enumerate()
            .map(|(setting, Setting { field, .. })| SettingChange {
                setting,
                old: field.get(old),
                new: field.get(new),
            })
            .filter(|change| change.old != change.new)
            .collect();
        let zones: Vec<_> = old
            .iter()
            .filter(|(zone, old)| new[zone] != **old)
            .map(|(zone, old)| ZoneChange { zone: *zone, old: old.clone(), new: new[zone].clone() })
            .collect();

        let mut named = old.clone();
        for change in &settings {
            layout.settings[change.setting].field.set(&mut named, &change.new);
        }
        let unnamed = zones
            .iter()
            .map(|change| change.zone)
            .filter(|zone| named[zone] != new[zone])
            .collect();
        Self { settings, zones, unnamed }
    }

    /// What it takes to give settings, by their index, new values in the coding `zones`.
    pub fn of_edits<'a>(
        layout: &Layout,
        zones: &Zones,
        edits: impl IntoIterator<Item = (usize, &'a [u8])>,
    ) -> Self {
        let mut new = zones.clone();
        for (setting, value) in edits {
            layout.settings[setting].field.set(&mut new, value);
        }
        Self::between(layout, zones, &new)
    }

    pub fn is_empty(&self) -> bool {
        self.zones.is_empty()
    }

    /// Why the plan needs `--dangerous`, one reason for each setting that does.
    pub fn dangers(&self, layout: &Layout) -> Vec<String> {
        let settings = self.settings.iter().filter_map(|change| {
            let setting = &layout.settings[change.setting];
            let reason = review::danger(setting).or_else(|| {
                let documented = setting.choices().contains(&change.new);
                (!documented).then_some("the new value has no documented meaning")
            })?;
            Some(format!("{} ({}): {reason}", setting.id, setting.title()))
        });
        let unnamed = self
            .unnamed
            .iter()
            .map(|zone| format!("zone {zone:04X}: changes bits that belong to no known setting"));
        settings.chain(unnamed).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    fn plan(edits: &[(&str, u8)]) -> (Layout, Plan) {
        let layout = testing::layout();
        let edits: Vec<_> =
            edits.iter().map(|(name, value)| (layout.find(name).unwrap(), [*value])).collect();
        let edits = edits.iter().map(|(setting, value)| (*setting, &value[..]));
        let plan = Plan::of_edits(&layout, &testing::zones(), edits);
        (layout, plan)
    }

    #[test]
    fn settings_of_one_zone_are_written_together() {
        let (_, plan) = plan(&[("BZ3", 1), ("D2E", 2), ("DZR", 1)]);
        assert_eq!(plan.settings.len(), 3);
        assert_eq!(plan.zones.len(), 2);
        let internet = plan.zones.iter().find(|change| change.zone == 0x2114).unwrap();
        assert_eq!((&internet.old[..], &internet.new[..]), (&[0x10, 0][..], &[0xD0, 0][..]));
        assert!(plan.unnamed.is_empty());
    }

    #[test]
    fn a_value_that_is_there_already_changes_nothing() {
        let (layout, plan) = plan(&[("BZ3", 0), ("DME", 0)]);
        assert!(plan.is_empty());
        assert!(plan.dangers(&layout).is_empty());
    }

    #[test]
    fn dangers_are_told_apart() {
        let (layout, open) = plan(&[("BZ3", 1)]);
        assert!(open.dangers(&layout).is_empty());

        let (layout, brand) = plan(&[("BZ3", 1), ("DME", 2)]);
        let dangers = brand.dangers(&layout);
        assert_eq!(dangers.len(), 1);
        assert!(dangers[0].starts_with("DME (Vehicle Manufacturer Brand): "), "{dangers:?}");

        let (layout, undocumented) = plan(&[("DUP", 3)]);
        assert!(undocumented.dangers(&layout)[0].contains("no documented meaning"));
    }

    #[test]
    fn bits_without_a_setting_are_noticed() {
        let layout = testing::layout();
        let mut new = testing::zones();
        new.get_mut(&0x2114).unwrap()[0] |= 0x81;
        let plan = Plan::between(&layout, &testing::zones(), &new);
        assert_eq!((plan.settings.len(), &plan.unnamed[..]), (1, &[0x2114][..]));
        assert_eq!(plan.dangers(&layout).len(), 1);
    }
}
