//! Loot persistence: boxes, items, known ids and effects.
use super::def::Effect;
use crate::rules::Tier;
use crate::store::{conv_err, enum_from, parse_ts, ts_str, Store};
use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemState {
    Bag,
    Equipped,
    Used,
}

impl ItemState {
    fn as_str(self) -> &'static str {
        match self {
            ItemState::Bag => "bag",
            ItemState::Equipped => "equipped",
            ItemState::Used => "used",
        }
    }

    fn parse(s: &str) -> rusqlite::Result<Self> {
        match s {
            "bag" => Ok(ItemState::Bag),
            "equipped" => Ok(ItemState::Equipped),
            "used" => Ok(ItemState::Used),
            _ => Err(conv_err(std::fmt::Error)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectStatus {
    Queued,
    Active,
    Done,
}

impl EffectStatus {
    fn as_str(self) -> &'static str {
        match self {
            EffectStatus::Queued => "queued",
            EffectStatus::Active => "active",
            EffectStatus::Done => "done",
        }
    }

    fn parse(s: &str) -> rusqlite::Result<Self> {
        match s {
            "queued" => Ok(EffectStatus::Queued),
            "active" => Ok(EffectStatus::Active),
            "done" => Ok(EffectStatus::Done),
            _ => Err(conv_err(std::fmt::Error)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BoxRow {
    pub id: i64,
    pub tier: Tier,
    pub source: String,
    pub source_id: String,
    pub dropped_at: DateTime<Utc>,
    pub opened_at: Option<DateTime<Utc>>,
    pub transmuted: bool,
}

#[derive(Debug, Clone)]
pub struct ItemRow {
    pub id: i64,
    pub item_id: String,
    pub acquired_at: DateTime<Utc>,
    pub state: ItemState,
    pub slot: Option<u32>,
    pub equipped_at: Option<DateTime<Utc>>,
    pub clean: bool,
}

#[derive(Debug, Clone)]
pub struct EffectRow {
    pub id: i64,
    pub item_row: i64,
    pub item_id: String,
    pub effect: Effect,
    pub key: String,
    pub curse: bool,
    pub left: Option<u32>,
    pub ends_at: Option<DateTime<Utc>>,
    pub status: EffectStatus,
    pub created_at: DateTime<Utc>,
}

/// An effect to insert: an `EffectRow` without its id.
#[derive(Debug, Clone)]
pub struct NewEffect {
    pub item_row: i64,
    pub item_id: String,
    pub effect: Effect,
    pub key: String,
    pub curse: bool,
    pub left: Option<u32>,
    pub ends_at: Option<DateTime<Utc>>,
    pub status: EffectStatus,
    pub created_at: DateTime<Utc>,
}

const BOX_COLS: &str = "id, tier, source, source_id, dropped_at, opened_at, transmuted";
const ITEM_COLS: &str = "id, item_id, acquired_at, state, slot, equipped_at, clean";
const EFFECT_COLS: &str = "id, item_row, item_id, effect, key, curse, left, ends_at, status, created_at";

fn opt_ts(s: Option<String>) -> rusqlite::Result<Option<DateTime<Utc>>> {
    s.map(|s| parse_ts(&s)).transpose()
}

fn box_from_row(r: &rusqlite::Row) -> rusqlite::Result<BoxRow> {
    Ok(BoxRow {
        id: r.get(0)?,
        tier: enum_from(&r.get::<_, String>(1)?)?,
        source: r.get(2)?,
        source_id: r.get(3)?,
        dropped_at: parse_ts(&r.get::<_, String>(4)?)?,
        opened_at: opt_ts(r.get(5)?)?,
        transmuted: r.get::<_, i64>(6)? != 0,
    })
}

fn item_from_row(r: &rusqlite::Row) -> rusqlite::Result<ItemRow> {
    Ok(ItemRow {
        id: r.get(0)?,
        item_id: r.get(1)?,
        acquired_at: parse_ts(&r.get::<_, String>(2)?)?,
        state: ItemState::parse(&r.get::<_, String>(3)?)?,
        slot: r.get::<_, Option<i64>>(4)?.map(|n| n.max(0) as u32),
        equipped_at: opt_ts(r.get(5)?)?,
        clean: r.get::<_, i64>(6)? != 0,
    })
}

fn effect_from_row(r: &rusqlite::Row) -> rusqlite::Result<EffectRow> {
    Ok(EffectRow {
        id: r.get(0)?,
        item_row: r.get(1)?,
        item_id: r.get(2)?,
        effect: serde_json::from_str(&r.get::<_, String>(3)?).map_err(conv_err)?,
        key: r.get(4)?,
        curse: r.get::<_, i64>(5)? != 0,
        left: r.get::<_, Option<i64>>(6)?.map(|n| n.max(0) as u32),
        ends_at: opt_ts(r.get(7)?)?,
        status: EffectStatus::parse(&r.get::<_, String>(8)?)?,
        created_at: parse_ts(&r.get::<_, String>(9)?)?,
    })
}

impl Store {
    pub fn insert_box(&self, tier: Tier, source: &str, source_id: &str, at: DateTime<Utc>) -> Result<i64> {
        let c = self.conn();
        c.execute(
            "INSERT INTO loot_boxes(tier, source, source_id, dropped_at) VALUES(?1, ?2, ?3, ?4)",
            params![tier.as_str(), source, source_id, ts_str(at)],
        )?;
        Ok(c.last_insert_rowid())
    }

    /// Boxes not yet opened, oldest first.
    pub fn unopened_boxes(&self) -> Result<Vec<BoxRow>> {
        let sql = format!("SELECT {BOX_COLS} FROM loot_boxes WHERE opened_at IS NULL ORDER BY dropped_at, id");
        let c = self.conn();
        let mut st = c.prepare(&sql)?;
        let rows = st.query_map([], box_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn box_row(&self, id: i64) -> Result<Option<BoxRow>> {
        let sql = format!("SELECT {BOX_COLS} FROM loot_boxes WHERE id=?1");
        Ok(self.conn().query_row(&sql, params![id], box_from_row).optional()?)
    }

    pub fn open_box_row(&self, id: i64, at: DateTime<Utc>) -> Result<()> {
        self.conn().execute("UPDATE loot_boxes SET opened_at=?1 WHERE id=?2", params![ts_str(at), id])?;
        Ok(())
    }

    /// Change a box's tier and mark it transmuted.
    pub fn set_box_tier(&self, id: i64, tier: Tier) -> Result<()> {
        self.conn().execute("UPDATE loot_boxes SET tier=?1, transmuted=1 WHERE id=?2", params![tier.as_str(), id])?;
        Ok(())
    }

    pub fn insert_item(&self, item_id: &str, at: DateTime<Utc>) -> Result<i64> {
        let c = self.conn();
        c.execute(
            "INSERT INTO loot_items(item_id, acquired_at, state) VALUES(?1, ?2, 'bag')",
            params![item_id, ts_str(at)],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn item_row(&self, id: i64) -> Result<Option<ItemRow>> {
        let sql = format!("SELECT {ITEM_COLS} FROM loot_items WHERE id=?1");
        Ok(self.conn().query_row(&sql, params![id], item_from_row).optional()?)
    }

    pub fn items_in(&self, state: ItemState) -> Result<Vec<ItemRow>> {
        let sql = format!("SELECT {ITEM_COLS} FROM loot_items WHERE state=?1 ORDER BY acquired_at, id");
        let c = self.conn();
        let mut st = c.prepare(&sql)?;
        let rows = st.query_map(params![state.as_str()], item_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Move an item to `state`. `equipped_at` is set to `at` when equipping and cleared otherwise.
    pub fn set_item_state(&self, id: i64, state: ItemState, slot: Option<u32>, at: DateTime<Utc>) -> Result<()> {
        let equipped_at = (state == ItemState::Equipped).then(|| ts_str(at));
        self.conn().execute(
            "UPDATE loot_items SET state=?1, slot=?2, equipped_at=?3 WHERE id=?4",
            params![state.as_str(), slot.map(i64::from), equipped_at, id],
        )?;
        Ok(())
    }

    pub fn set_item_clean(&self, id: i64) -> Result<()> {
        self.conn().execute("UPDATE loot_items SET clean=1 WHERE id=?1", params![id])?;
        Ok(())
    }

    /// `kind` is "item" or "rule".
    pub fn is_known(&self, kind: &str, id: &str) -> Result<bool> {
        Ok(self
            .conn()
            .query_row("SELECT 1 FROM loot_known WHERE kind=?1 AND id=?2", params![kind, id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn mark_known(&self, kind: &str, id: &str, at: DateTime<Utc>) -> Result<()> {
        self.conn().execute(
            "INSERT OR IGNORE INTO loot_known(kind, id, at) VALUES(?1, ?2, ?3)",
            params![kind, id, ts_str(at)],
        )?;
        Ok(())
    }

    pub fn known(&self, kind: &str) -> Result<Vec<String>> {
        let c = self.conn();
        let mut st = c.prepare("SELECT id FROM loot_known WHERE kind=?1 ORDER BY at, id")?;
        let rows = st.query_map(params![kind], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn insert_effect(&self, e: &NewEffect) -> Result<i64> {
        let c = self.conn();
        c.execute(
            "INSERT INTO loot_effects(item_row, item_id, effect, key, curse, left, ends_at, status, created_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                e.item_row,
                e.item_id,
                serde_json::to_string(&e.effect)?,
                e.key,
                e.curse,
                e.left.map(i64::from),
                e.ends_at.map(ts_str),
                e.status.as_str(),
                ts_str(e.created_at),
            ],
        )?;
        Ok(c.last_insert_rowid())
    }

    /// Effects in any of `status`, in creation order.
    pub fn effects_with(&self, status: &[EffectStatus]) -> Result<Vec<EffectRow>> {
        if status.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; status.len()].join(",");
        let sql = format!("SELECT {EFFECT_COLS} FROM loot_effects WHERE status IN ({marks}) ORDER BY created_at, id");
        let c = self.conn();
        let mut st = c.prepare(&sql)?;
        let rows = st.query_map(rusqlite::params_from_iter(status.iter().map(|s| s.as_str())), effect_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn update_effect(&self, id: i64, left: Option<u32>, ends_at: Option<DateTime<Utc>>, status: EffectStatus) -> Result<()> {
        self.conn().execute(
            "UPDATE loot_effects SET left=?1, ends_at=?2, status=?3 WHERE id=?4",
            params![left.map(i64::from), ends_at.map(ts_str), status.as_str(), id],
        )?;
        Ok(())
    }

    pub fn set_quest_deadline(&self, quest_row: i64, deadline: DateTime<Utc>) -> Result<()> {
        self.conn().execute("UPDATE quests SET deadline=?1 WHERE id=?2", params![ts_str(deadline), quest_row])?;
        Ok(())
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::loot::Length;
    use crate::event::EventKind;
    use chrono::{Duration, Utc};

    #[test]
    fn migrates_v5_to_v6() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rpg.db");
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta VALUES('schema_version', '5');",
            )
            .unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(s.meta_get("schema_version").unwrap().as_deref(), Some("6"));
        assert!(s.unopened_boxes().unwrap().is_empty());
        assert!(s.items_in(ItemState::Bag).unwrap().is_empty());
        assert!(s.effects_with(&[EffectStatus::Active]).unwrap().is_empty());
        assert!(s.known("item").unwrap().is_empty());
    }

    #[test]
    fn box_round_trip() {
        let s = Store::open_in_memory().unwrap();
        let t = Utc::now();
        let a = s.insert_box(Tier::Gold, "achievement", "rule-a", t).unwrap();
        let b = s.insert_box(Tier::Bronze, "quest", "q1", t + Duration::seconds(5)).unwrap();
        let ids: Vec<i64> = s.unopened_boxes().unwrap().iter().map(|r| r.id).collect();
        assert_eq!(ids, [a, b]);
        let row = s.box_row(a).unwrap().unwrap();
        assert_eq!((row.tier, row.source.as_str(), row.source_id.as_str()), (Tier::Gold, "achievement", "rule-a"));
        assert!(row.opened_at.is_none() && !row.transmuted);
        s.set_box_tier(a, Tier::Platinum).unwrap();
        let row = s.box_row(a).unwrap().unwrap();
        assert_eq!(row.tier, Tier::Platinum);
        assert!(row.transmuted);
        s.open_box_row(a, t).unwrap();
        assert!(s.box_row(a).unwrap().unwrap().opened_at.is_some());
        let ids: Vec<i64> = s.unopened_boxes().unwrap().iter().map(|r| r.id).collect();
        assert_eq!(ids, [b]);
        assert!(s.box_row(999).unwrap().is_none());
    }

    #[test]
    fn item_state_and_slot_round_trip() {
        let s = Store::open_in_memory().unwrap();
        let t = Utc::now();
        let id = s.insert_item("lucky-penny", t).unwrap();
        let row = s.item_row(id).unwrap().unwrap();
        assert_eq!((row.state, row.slot, row.clean), (ItemState::Bag, None, false));
        assert!(row.equipped_at.is_none());
        s.set_item_state(id, ItemState::Equipped, Some(2), t).unwrap();
        let row = s.item_row(id).unwrap().unwrap();
        assert_eq!((row.state, row.slot), (ItemState::Equipped, Some(2)));
        assert!(row.equipped_at.is_some());
        assert_eq!(s.items_in(ItemState::Equipped).unwrap().len(), 1);
        assert!(s.items_in(ItemState::Bag).unwrap().is_empty());
        s.set_item_state(id, ItemState::Used, None, t).unwrap();
        let row = s.item_row(id).unwrap().unwrap();
        assert_eq!((row.state, row.slot), (ItemState::Used, None));
        s.set_item_clean(id).unwrap();
        assert!(s.item_row(id).unwrap().unwrap().clean);
    }

    #[test]
    fn known_is_per_kind() {
        let s = Store::open_in_memory().unwrap();
        let t = Utc::now();
        assert!(!s.is_known("item", "x").unwrap());
        s.mark_known("item", "x", t).unwrap();
        s.mark_known("item", "x", t).unwrap();
        assert!(s.is_known("item", "x").unwrap());
        assert!(!s.is_known("rule", "x").unwrap());
        s.mark_known("rule", "r", t).unwrap();
        assert_eq!(s.known("item").unwrap(), ["x"]);
        assert_eq!(s.known("rule").unwrap(), ["r"]);
    }

    #[test]
    fn effect_round_trip_keeps_effect_json() {
        let s = Store::open_in_memory().unwrap();
        let t = Utc::now();
        let effect = Effect::XpBoost { kinds: vec![EventKind::Commit], mult: 1.5, len: Length::Events(3) };
        let ne = NewEffect {
            item_row: 7,
            item_id: "boost".into(),
            effect: effect.clone(),
            key: "k".into(),
            curse: true,
            left: Some(3),
            ends_at: Some(t),
            status: EffectStatus::Queued,
            created_at: t,
        };
        let id = s.insert_effect(&ne).unwrap();
        let rows = s.effects_with(&[EffectStatus::Queued, EffectStatus::Active]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].id, rows[0].effect.clone()), (id, effect));
        assert!(rows[0].curse && rows[0].left == Some(3) && rows[0].item_row == 7);
        s.update_effect(id, Some(2), None, EffectStatus::Active).unwrap();
        let rows = s.effects_with(&[EffectStatus::Active]).unwrap();
        assert_eq!((rows[0].left, rows[0].ends_at, rows[0].status), (Some(2), None, EffectStatus::Active));
        assert!(s.effects_with(&[EffectStatus::Queued]).unwrap().is_empty());
        assert!(s.effects_with(&[]).unwrap().is_empty());
    }

    #[test]
    fn quest_deadline_updates() {
        let s = Store::open_in_memory().unwrap();
        let t = Utc::now();
        s.conn()
            .execute(
                "INSERT INTO quests(quest_id, name, tier, status, trigger_event_id, binding, steps, progress, accepted_at, deadline, chain_at_start, multiplier, xp)
                 VALUES('q','Q','bronze','active','e','{}','[]','[]',?1,?1,0,1.0,0)",
                rusqlite::params![t.to_rfc3339()],
            )
            .unwrap();
        let later = t + Duration::minutes(30);
        s.set_quest_deadline(1, later).unwrap();
        assert_eq!(s.active_quest().unwrap().unwrap().deadline.timestamp_millis(), later.timestamp_millis());
    }
}
