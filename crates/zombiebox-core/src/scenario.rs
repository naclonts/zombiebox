//! Scenario metadata shared by the native and browser hosts.
use serde::Deserialize;
use std::sync::OnceLock;

include!(concat!(env!("OUT_DIR"), "/scenarios.rs"));

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub id: String,
    pub title: String,
    pub backend: ScenarioBackend,
    pub description: String,
    pub action: String,
    pub atlas: bool,
    pub seed_label: bool,
    pub objective_stages: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioBackend {
    County,
    Birch,
    BirchEdited,
    Rain,
    FortDefense,
}

pub fn scenarios() -> &'static [Scenario] {
    static CATALOG: OnceLock<Vec<Scenario>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let entries: Vec<Scenario> =
            serde_json::from_str(SCENARIO_CATALOG_JSON).expect("invalid scenario catalog");
        let mut ids = std::collections::HashSet::new();
        for entry in &entries {
            assert!(
                !entry.id.is_empty() && ids.insert(&entry.id),
                "invalid or duplicate scenario id"
            );
        }
        entries
    })
}

pub fn scenario(id: &str) -> Option<&'static Scenario> {
    scenarios().iter().find(|s| s.id == id)
}

/// Build an authored variant from the same validated Birch content format.
pub fn edited_birch(seed: u64) -> Result<crate::ActionGame, String> {
    let content = crate::action::BirchContent::parse(
        include_str!("../../../content/story/scenarios/birch/edited-block.json"),
        include_str!("../../../content/story/scenarios/birch/exterior.txt"),
        include_str!("../../../content/story/scenarios/birch/roster.json"),
        include_str!("../../../content/story/scenarios/birch/objective.json"),
    )?;
    crate::ActionGame::authored_birch(seed, &content)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_ids_are_unique_and_authored_variant_launches() {
        assert!(scenario("county").unwrap().atlas);
        assert!(!scenario("birch").unwrap().atlas);
        assert_eq!(scenario("rain").unwrap().backend, ScenarioBackend::Rain);
        let fort = scenario("fort-defense").expect("fort-defense scenario must exist");
        assert_eq!(fort.backend, ScenarioBackend::FortDefense);
        assert!(!fort.atlas && fort.seed_label);
        assert!(scenario("unknown").is_none());
        edited_birch(42).expect("edited Birch content must load");
    }
}
