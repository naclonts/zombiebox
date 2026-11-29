use super::{BLOCK_HEIGHT, BLOCK_WIDTH, MonsterKind, NUM_FLOORS};
use serde::Deserialize;
use std::{collections::HashSet, sync::OnceLock};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Roster {
    schema_version: u16,
    members: Vec<Member>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Member {
    pub id: u16,
    pub kind: MonsterKind,
    pub variant: u8,
    pub at: [usize; 3],
}

fn parse(source: &str) -> Result<Vec<Member>, String> {
    let roster: Roster = serde_json::from_str(source).map_err(|e| e.to_string())?;
    if roster.schema_version != 1 {
        return Err(format!(
            "unsupported schema_version {}",
            roster.schema_version
        ));
    }
    if roster.members.is_empty() {
        return Err("members must contain at least one infected".into());
    }
    let mut ids = HashSet::new();
    let mut tiles = HashSet::new();
    for member in &roster.members {
        if member.id == 0 || !ids.insert(member.id) {
            return Err(format!("zero or duplicate member id {}", member.id));
        }
        let [x, y, floor] = member.at;
        if x >= BLOCK_WIDTH || y >= BLOCK_HEIGHT || floor >= NUM_FLOORS || !tiles.insert(member.at)
        {
            return Err(format!(
                "member {} has invalid or occupied tile {:?}",
                member.id, member.at
            ));
        }
    }
    Ok(roster.members)
}

pub(super) fn members() -> &'static [Member] {
    static MEMBERS: OnceLock<Vec<Member>> = OnceLock::new();
    MEMBERS.get_or_init(|| {
        parse(include_str!(
            "../../../../../content/story/scenarios/birch/roster.json"
        ))
        .unwrap_or_else(|error| panic!("birch/roster.json: {error}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_bundles_report_schema_identity_kind_and_position_errors() {
        let member = r#"{"id":7,"kind":"brisk","variant":0,"at":[1,2,0]}"#;
        let source = format!(r#"{{"schema_version":1,"members":[{member}]}}"#);
        assert!(parse(&source).is_ok());
        for invalid in [
            source.replace("version\":1", "version\":2"),
            source.replace(member, &format!("{member},{member}")),
            source.replace("brisk", "unknown"),
            source.replace("[1,2,0]", "[1,2,4]"),
        ] {
            assert!(parse(&invalid).is_err());
        }
    }
}
