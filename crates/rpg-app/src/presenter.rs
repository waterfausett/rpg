//! What to show, and when: XP toasts, the one-at-a-time banner queue, Do Not
//! Disturb, and collapsing of achievement storms / away batches. Pure (no Tauri).
use rpg_core::engine::{Outcome, SkillLevelUp, Unlock};
use rpg_core::event::{Event, EventKind};
use rpg_core::loot::ItemDef;
use rpg_core::quests::state::Offer;
use rpg_core::rules::{Announce, Tier};
use std::collections::VecDeque;

/// More unlocks than this in one live batch is a storm.
pub const STORM_CAP: usize = 3;

pub const ACHIEVEMENT_TITLE: &str = "✦ NEW ACHIEVEMENT ✦";
pub const LEVEL_UP_TITLE: &str = "✦ LEVEL UP ✦";
pub const LOOT_TITLE: &str = "✦ LOOT ✦";
pub const CURSE_TITLE: &str = "✦ CURSED ✦";
pub const AWAY_TITLE: &str = "✦ WHILE YOU WERE AWAY ✦";
pub const STORM_TITLE: &str = "✦ ACHIEVEMENT STORM ✦";
pub const NOTICE_TITLE: &str = "✦ RPG ✦";
pub const TEST_NAME: &str = "Test Achievement";
pub const AWAY_LABEL: &str = "while you were away";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub amount: u64,
    pub label: String,
    /// A plain message (e.g. "Hooks installed") instead of "+N exp".
    pub notice: bool,
    /// A skill level-up ("TypeScript Lv 9"), shown as a plain message in skill colors.
    pub skill: bool,
    /// Set for an achievement toast (an unlock announced as a toast): its tier.
    pub tier: Option<Tier>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerKind {
    Achievement,
    LevelUp,
    /// Loot boxes dropped: one banner per batch, in the highest box's tier colors.
    Drop,
    /// A curse revealed its true item. Queued like an achievement.
    Curse,
    AwaySummary,
    /// The result of something the user asked for (tray install/uninstall failed).
    Notice,
    /// A quest offer with Accept / Pass; it jumps the queue and never waits out DND.
    QuestOffer,
    /// Several summoned quests to pick one from (Crossroads Horn); queued and dropped like an offer.
    QuestChoice,
    /// A sample achievement the user asked for (Settings → Notifications → Test): looks
    /// like an achievement banner, but jumps the queue like a notice and ignores DND.
    TestAchievement,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoundKey {
    Achievement { rule_id: String, tier: Tier },
    LevelUp,
    Loot,
    Summary,
    Silent,
}

/// What an achievement banner needs to resolve its flavor text right before it
/// is shown (LLM text is rendered lazily, only for unlocks that get a banner).
#[derive(Debug, Clone)]
pub struct FlavorSource {
    pub unlock: Unlock,
    pub event: Event,
}

#[derive(Debug, Clone)]
pub struct Banner {
    pub kind: BannerKind,
    pub title: String,
    pub name: String,
    /// Empty for achievements until resolved from `flavor` (see `text_ready`).
    pub text: String,
    /// False until an achievement's flavor text has been resolved into `text`.
    pub text_ready: bool,
    pub reward: String,
    pub tier: Option<Tier>,
    pub sound_key: SoundKey,
    pub flavor: Option<FlavorSource>,
    /// Summary banners: how many achievements and how much of their exp they stand for.
    pub more: Option<(usize, u64)>,
    /// Quest offers: the runtime's offer id and the offer. `text` starts as its fallback.
    pub offer: Option<(u64, Offer)>,
    /// Quest choices: every offer to pick from (`offer` holds the first). Empty otherwise.
    pub choices: Vec<Offer>,
}

#[derive(Default)]
pub struct Presenter {
    toasts: Vec<Toast>,
    banners: VecDeque<Banner>,
    showing: bool,
    dnd: bool,
}

impl Presenter {
    pub fn new() -> Presenter {
        Presenter::default()
    }

    /// Queue what a processed batch should show. Away batches (events from while
    /// the app was closed) and live storms (more than `STORM_CAP` unlocks)
    /// collapse: one toast, the 3 biggest unlocks, a summary, one level-up.
    /// Skill level-ups are toasts after the exp toasts, one per skill (its highest level).
    pub fn push(&mut self, batch: &[(Event, Outcome)], away: bool, items: &[ItemDef]) {
        self.push_xp(batch, away);
        self.push_loot(batch, items);
        if !self.dnd {
            self.toasts.extend(skill_toasts(batch.iter().flat_map(|(_, o)| &o.skill_level_ups)));
        }
    }

    /// A drop banner (one for all the boxes; none under DND) and a curse banner per reveal.
    fn push_loot(&mut self, batch: &[(Event, Outcome)], items: &[ItemDef]) {
        let events = batch.iter().flat_map(|(_, o)| &o.loot_events);
        let mut boxes: Vec<Tier> = vec![];
        for e in events {
            match e.kind {
                EventKind::LootDropped => {
                    let tier = e.data["box_tier"].as_str().and_then(tier_from_str);
                    boxes.extend(tier);
                }
                EventKind::CurseRevealed => {
                    let def = e.data["item_id"].as_str().and_then(|id| items.iter().find(|i| i.id == id));
                    self.banners.push_back(curse(def));
                }
                _ => {}
            }
        }
        if let (false, Some(&top)) = (self.dnd, boxes.iter().max_by_key(|t| t.rank())) {
            self.banners.push_back(drop_banner(boxes.len(), top));
        }
    }

    fn push_xp(&mut self, batch: &[(Event, Outcome)], away: bool) {
        // Only banner-announced unlocks become banners (and count toward a storm).
        let unlocks: Vec<(&Event, &Unlock)> = batch
            .iter()
            .flat_map(|(e, o)| o.unlocks.iter().filter(|u| u.announce == Announce::Banner).map(move |u| (e, u)))
            .collect();
        let level_ups: Vec<u32> = batch.iter().flat_map(|(_, o)| o.level_ups.iter().copied()).collect();
        let gains = batch.iter().flat_map(|(_, o)| &o.xp_gains);

        let storm = away || unlocks.len() > STORM_CAP;
        if !storm {
            if !self.dnd {
                self.toasts.extend(gains.map(|g| Toast {
                    amount: g.amount,
                    label: g.label.clone(),
                    notice: false,
                    skill: false,
                    tier: g.achievement.filter(|&(_, a)| a == Announce::Toast).map(|(t, _)| t),
                }));
            }
            self.banners.extend(unlocks.iter().map(|(e, u)| achievement(e, u)));
            self.banners.extend(level_ups.into_iter().map(level_up));
            return;
        }

        let sum: u64 = gains.map(|g| g.amount).sum();
        if sum > 0 && !self.dnd {
            self.toasts.push(Toast { amount: sum, label: if away { AWAY_LABEL.into() } else { String::new() }, notice: false, skill: false, tier: None });
        }
        let achs = unlocks.iter().map(|(e, u)| achievement(e, u)).collect();
        self.banners.extend(collapse(achs, (0, 0), away));
        if let Some(&top) = level_ups.iter().max() {
            self.banners.push_back(level_up(top));
        }
    }

    /// Report the result of a user action. Success is a small toast; failure a
    /// silent banner at the head of the queue. Both ignore DND: the user just asked.
    pub fn notice(&mut self, ok: bool, title: &str, detail: &str) {
        if ok {
            self.toasts.push(Toast { amount: 0, label: title.into(), notice: true, skill: false, tier: None });
            return;
        }
        self.banners.push_front(Banner {
            kind: BannerKind::Notice,
            title: NOTICE_TITLE.into(),
            name: title.into(),
            text: detail.into(),
            text_ready: true,
            reward: String::new(),
            tier: None,
            sound_key: SoundKey::Silent,
            flavor: None,
            more: None,
            offer: None,
            choices: vec![],
        });
    }

    /// Show a sample `tier` achievement the way `announce` says: a banner next in the
    /// queue, or a toast. It awards and stores nothing; like a failed notice it ignores
    /// DND, since the user just asked for it.
    pub fn test_achievement(&mut self, tier: Tier, announce: Announce) {
        if announce == Announce::Toast {
            self.toasts.push(Toast { amount: 0, label: TEST_NAME.into(), notice: false, skill: false, tier: Some(tier) });
            return;
        }
        self.banners.push_front(Banner {
            kind: BannerKind::TestAchievement,
            title: ACHIEVEMENT_TITLE.into(),
            name: TEST_NAME.into(),
            text: "This is what an unlock looks like. No exp was harmed in the making of this banner.".into(),
            text_ready: true,
            reward: "+0 exp".into(),
            tier: Some(tier),
            // No rule id: the tier's sound, else the default achievement sound.
            sound_key: SoundKey::Achievement { rule_id: String::new(), tier },
            flavor: None,
            more: None,
            offer: None,
            choices: vec![],
        });
    }

    /// Queue quest offer `id` at the head of the queue (ahead of notices too: its clock
    /// only starts once shown, but the runtime drops it if it waits too long).
    pub fn offer(&mut self, id: u64, offer: Offer) {
        self.banners.push_front(Banner {
            kind: BannerKind::QuestOffer,
            title: format!("◆ {} QUEST OFFERED ◆", offer.tier.label().to_uppercase()),
            name: offer.name.clone(),
            text: offer.fallback.clone(),
            text_ready: false,
            reward: format!("+{} exp", offer.reward),
            tier: Some(offer.tier),
            sound_key: SoundKey::Silent,
            flavor: None,
            more: None,
            offer: Some((id, offer)),
            choices: vec![],
        });
    }

    /// Queue a choice of several summoned quests under `id`, at the head like `offer`.
    pub fn choice(&mut self, id: u64, offers: Vec<Offer>) {
        let Some(first) = offers.first().cloned() else { return };
        let tier = offers.iter().map(|o| o.tier).max_by_key(|t| t.rank());
        self.banners.push_front(Banner {
            kind: BannerKind::QuestChoice,
            title: "◆ CHOOSE YOUR QUEST ◆".into(),
            name: "The Crossroads".into(),
            text: format!("{} roads, one horn. Pick fast.", offers.len()),
            text_ready: true,
            reward: String::new(),
            tier,
            sound_key: SoundKey::Silent,
            flavor: None,
            more: None,
            offer: Some((id, first)),
            choices: offers,
        });
    }

    /// Remove queued offer `id`. False if it isn't queued (showing, or already gone).
    pub fn withdraw_offer(&mut self, id: u64) -> bool {
        let before = self.banners.len();
        self.banners.retain(|b| offer_id(b) != Some(id));
        self.banners.len() != before
    }

    /// DND on: pending and new toasts are dropped, banners wait, and queued offers are
    /// removed (their ids are returned, for the caller to drop). Off: banners flow again.
    /// Turning DND off with more than `STORM_CAP` achievement banners queued
    /// collapses the backlog into storm form (3 biggest, one summary, last level-up).
    pub fn set_dnd(&mut self, on: bool) -> Vec<u64> {
        let was = self.dnd;
        self.dnd = on;
        if on {
            self.toasts.clear();
            let withdrawn = self.banners.iter().filter_map(offer_id).collect();
            self.banners.retain(|b| !is_offer(b.kind) && b.kind != BannerKind::Drop);
            return withdrawn;
        } else if was {
            self.collapse_backlog();
        }
        vec![]
    }

    fn collapse_backlog(&mut self) {
        let achs = self.banners.iter().filter(|b| b.kind == BannerKind::Achievement).count();
        if achs <= STORM_CAP {
            return;
        }
        let mut achievements = vec![];
        let mut carried = (0, 0);
        let mut last_level_up = None;
        let mut notices = vec![];
        let mut loot = vec![];
        for b in self.banners.drain(..) {
            match b.kind {
                BannerKind::Notice | BannerKind::QuestOffer | BannerKind::QuestChoice | BannerKind::TestAchievement => notices.push(b),
                BannerKind::Achievement => achievements.push(b),
                BannerKind::Drop | BannerKind::Curse => loot.push(b),
                BannerKind::AwaySummary => {
                    let (n, xp) = b.more.unwrap_or_default();
                    carried = (carried.0 + n, carried.1 + xp);
                }
                // Levels only go up, so the last one queued is the highest.
                BannerKind::LevelUp => last_level_up = Some(b),
            }
        }
        self.banners.extend(notices);
        self.banners.extend(collapse(achievements, carried, false));
        self.banners.extend(last_level_up);
        self.banners.extend(loot);
    }

    /// Take all pending toasts.
    pub fn next_toasts(&mut self) -> Vec<Toast> {
        std::mem::take(&mut self.toasts)
    }

    /// The next banner to show, or `None` while one is showing, DND is on (unless a
    /// notice is next), or the queue is empty.
    pub fn next_banner(&mut self) -> Option<Banner> {
        let notice_next = self.banners.front().is_some_and(|b| ignores_dnd(b.kind));
        if self.showing || (self.dnd && !notice_next) {
            return None;
        }
        let b = self.banners.pop_front()?;
        self.showing = true;
        Some(b)
    }

    /// The showing banner went away (timed out or clicked).
    pub fn banner_done(&mut self) {
        self.showing = false;
    }

    /// Put a banner taken with `next_banner` back at the head of the queue
    /// (e.g. DND came on), keeping any text already resolved. It is no longer showing.
    pub fn requeue_front(&mut self, b: Banner) {
        self.banners.push_front(b);
        self.showing = false;
    }

    /// Last check before a taken banner goes on screen: `Some` to show it, or
    /// `None` when DND came on meanwhile (it is requeued at the front, except an
    /// offer, which is dropped: the caller tells the runtime).
    pub fn confirm_show(&mut self, b: Banner) -> Option<Banner> {
        match b.kind {
            k if ignores_dnd(k) => Some(b),
            _ if !self.dnd => Some(b),
            k if is_offer(k) => {
                self.showing = false;
                None
            }
            _ => {
                self.requeue_front(b);
                None
            }
        }
    }
}

/// Banners the user just asked for: they show even under DND.
fn ignores_dnd(kind: BannerKind) -> bool {
    matches!(kind, BannerKind::Notice | BannerKind::TestAchievement)
}

/// Banners with an offer id: they are dropped, not requeued, when DND comes on.
fn is_offer(kind: BannerKind) -> bool {
    matches!(kind, BannerKind::QuestOffer | BannerKind::QuestChoice)
}

fn offer_id(b: &Banner) -> Option<u64> {
    b.offer.as_ref().map(|(id, _)| *id)
}

/// One toast per skill that leveled up, at its highest new level, in first-leveled order.
fn skill_toasts<'a>(ups: impl Iterator<Item = &'a SkillLevelUp>) -> Vec<Toast> {
    let mut best: Vec<&SkillLevelUp> = vec![];
    for u in ups {
        match best.iter_mut().find(|b| b.skill_id == u.skill_id) {
            Some(b) if u.level > b.level => *b = u,
            Some(_) => {}
            None => best.push(u),
        }
    }
    best.into_iter()
        .map(|u| Toast { amount: 0, label: format!("{} Lv {}", u.name, u.level), notice: true, skill: true, tier: None })
        .collect()
}

/// Storm form: the `STORM_CAP` biggest achievements (tier, then xp, then
/// earliest event; stable), then one summary for the rest plus `carried`
/// (achievements already summarized earlier), if there are any.
fn collapse(mut achs: Vec<Banner>, carried: (usize, u64), away: bool) -> Vec<Banner> {
    let key = |b: &Banner| {
        let src = b.flavor.as_ref().expect("achievement banners carry their unlock");
        (src.unlock.tier.rank(), src.unlock.xp, src.event.ts)
    };
    achs.sort_by(|a, b| {
        let (ta, xa, sa) = key(a);
        let (tb, xb, sb) = key(b);
        tb.cmp(&ta).then(xb.cmp(&xa)).then(sa.cmp(&sb))
    });
    let rest = achs.split_off(achs.len().min(STORM_CAP));
    let n = carried.0 + rest.len();
    let xp = carried.1 + rest.iter().map(|b| key(b).1).sum::<u64>();
    if n > 0 {
        achs.push(Banner {
            kind: BannerKind::AwaySummary,
            title: if away { AWAY_TITLE } else { STORM_TITLE }.into(),
            name: if away { "Welcome back, Crawler" } else { "The loot keeps coming" }.into(),
            text: format!("…and {n} more achievement{}, plus {xp} exp.", if n == 1 { "" } else { "s" }),
            text_ready: true,
            reward: format!("+{xp} exp"),
            tier: None,
            sound_key: SoundKey::Summary,
            flavor: None,
            more: Some((n, xp)),
            offer: None,
            choices: vec![],
        });
    }
    achs
}

fn achievement(ev: &Event, u: &Unlock) -> Banner {
    Banner {
        kind: BannerKind::Achievement,
        title: ACHIEVEMENT_TITLE.into(),
        name: u.title.clone(),
        text: String::new(),
        reward: format!("+{} exp", u.xp),
        tier: Some(u.tier),
        sound_key: SoundKey::Achievement { rule_id: u.base_rule_id.clone(), tier: u.tier },
        flavor: Some(FlavorSource { unlock: u.clone(), event: ev.clone() }),
        text_ready: false,
        more: None,
        offer: None,
        choices: vec![],
    }
}

fn tier_from_str(s: &str) -> Option<Tier> {
    [Tier::Bronze, Tier::Silver, Tier::Gold, Tier::Platinum, Tier::Legendary, Tier::Celestial].into_iter().find(|t| t.as_str() == s)
}

fn drop_banner(n: usize, top: Tier) -> Banner {
    Banner {
        kind: BannerKind::Drop,
        title: LOOT_TITLE.into(),
        name: if n == 1 { format!("A {} Box drops!", top.label()) } else { format!("{n} boxes drop!") },
        text: "It's in your inventory. Open it on the character sheet.".into(),
        text_ready: true,
        reward: String::new(),
        tier: Some(top),
        sound_key: SoundKey::Loot,
        flavor: None,
        more: None,
        offer: None,
        choices: vec![],
    }
}

/// The reveal of a cursed item's true self. Static text only: no LLM flavor here.
fn curse(def: Option<&ItemDef>) -> Banner {
    Banner {
        kind: BannerKind::Curse,
        title: CURSE_TITLE.into(),
        name: def.map_or("Unknown relic", |d| d.name.as_str()).into(),
        text: def.and_then(|d| d.curse_fallback.clone()).unwrap_or_default(),
        text_ready: true,
        reward: String::new(),
        tier: None,
        sound_key: SoundKey::Silent,
        flavor: None,
        more: None,
        offer: None,
        choices: vec![],
    }
}

fn level_up(level: u32) -> Banner {
    Banner {
        kind: BannerKind::LevelUp,
        title: LEVEL_UP_TITLE.into(),
        name: format!("Level {level}"),
        text: "The dungeon has noticed you. That is rarely good news.".into(),
        reward: String::new(),
        tier: None,
        sound_key: SoundKey::LevelUp,
        flavor: None,
        text_ready: true,
        more: None,
        offer: None,
        choices: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone, Utc};
    use rpg_core::engine::XpGain;
    use rpg_core::event::{EventKind, Source};
    use rpg_core::quests::state::Offer;

    fn ev(secs: i64) -> Event {
        let mut e = Event::new(EventKind::Commit, Source::Git, Some("r".into()), serde_json::json!({}));
        e.ts = Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap() + Duration::seconds(secs);
        e
    }

    fn unlock(id: i64, tier: Tier, xp: u64) -> Unlock {
        Unlock {
            unlock_id: id,
            rule_id: format!("rule{id}"),
            base_rule_id: format!("rule{id}"),
            name: format!("Ach {id}"),
            title: format!("Ach {id}"),
            tier,
            xp,
            findings: serde_json::json!({}),
            unlock_count: 1,
            last_unlocked_at: None,
            announce: Announce::Banner,
        }
    }

    fn toast_unlock(id: i64, tier: Tier, xp: u64) -> Unlock {
        Unlock { announce: Announce::Toast, ..unlock(id, tier, xp) }
    }

    /// One event per unlock, `secs` apart, each with a 10 exp commit gain plus the unlock's xp.
    fn batch(unlocks: Vec<Unlock>) -> Vec<(Event, Outcome)> {
        unlocks
            .into_iter()
            .enumerate()
            .map(|(i, u)| {
                let o = Outcome {
                    xp_gains: vec![
                        XpGain { amount: 10, label: "commit".into(), achievement: None },
                        XpGain { amount: u.xp, label: u.title.clone(), achievement: Some((u.tier, u.announce)) },
                    ],
                    unlocks: vec![u],
                    ..Default::default()
                };
                (ev(i as i64), o)
            })
            .collect()
    }

    fn names(p: &mut Presenter) -> Vec<String> {
        let mut out = vec![];
        while let Some(b) = p.next_banner() {
            out.push(b.name.clone());
            p.banner_done();
        }
        out
    }

    fn drain(p: &mut Presenter) -> Vec<Banner> {
        let mut out = vec![];
        while let Some(b) = p.next_banner() {
            out.push(b);
            p.banner_done();
        }
        out
    }

    fn skill_up(id: &str, level: u32) -> SkillLevelUp {
        SkillLevelUp { skill_id: id.into(), name: id.to_uppercase(), level }
    }

    #[test]
    fn skill_level_ups_toast_once_per_skill_after_exp() {
        let mut p = Presenter::new();
        let mut a = Outcome { xp_gains: vec![XpGain { amount: 10, label: "commit".into(), achievement: None }], ..Default::default() };
        a.skill_level_ups = vec![skill_up("ts", 2), skill_up("ts", 3), skill_up("yaml", 4)];
        let b = Outcome { skill_level_ups: vec![skill_up("ts", 4)], ..Default::default() };
        p.push(&[(ev(0), a), (ev(1), b)], false, &[]);
        let labels: Vec<(String, bool)> = p.next_toasts().into_iter().map(|t| (t.label, t.skill)).collect();
        assert_eq!(labels, vec![("commit".into(), false), ("TS Lv 4".into(), true), ("YAML Lv 4".into(), true)]);
        assert!(p.next_banner().is_none(), "skills never get a banner");

        p.set_dnd(true);
        p.push(&[(ev(2), Outcome { skill_level_ups: vec![skill_up("ts", 5)], ..Default::default() })], true, &[]);
        assert!(p.next_toasts().is_empty(), "DND drops skill toasts like other toasts");
    }

    #[test]
    fn ladder_banner_name_leaves_the_tier_to_its_color() {
        let mut p = Presenter::new();
        let u = Unlock { name: "Ach 1 (Silver)".into(), title: "Ach 1".into(), ..unlock(1, Tier::Silver, 100) };
        p.push(&batch(vec![u]), false, &[]);
        let b = p.next_banner().expect("banner");
        assert_eq!((b.name.as_str(), b.reward.as_str(), b.tier), ("Ach 1", "+100 exp", Some(Tier::Silver)));
    }

    #[test]
    fn live_batch_toasts_and_queued_banners() {
        let mut p = Presenter::new();
        p.push(&batch(vec![unlock(1, Tier::Bronze, 250), unlock(2, Tier::Silver, 500)]), false, &[]);
        let toasts = p.next_toasts();
        assert_eq!(toasts.len(), 4, "every xp gain is a toast: {toasts:?}");
        assert_eq!(toasts[0], Toast { amount: 10, label: "commit".into(), notice: false, skill: false, tier: None });
        assert!(p.next_toasts().is_empty(), "toasts are drained");

        let first = p.next_banner().expect("first banner");
        assert_eq!(first.kind, BannerKind::Achievement);
        assert_eq!(first.title, ACHIEVEMENT_TITLE);
        assert_eq!(first.name, "Ach 1");
        assert_eq!(first.reward, "+250 exp");
        assert_eq!(first.tier, Some(Tier::Bronze));
        assert_eq!(first.sound_key, SoundKey::Achievement { rule_id: "rule1".into(), tier: Tier::Bronze });
        assert_eq!(first.flavor.as_ref().unwrap().unlock.unlock_id, 1);
        assert!(p.next_banner().is_none(), "second waits while the first shows");
        p.banner_done();
        assert_eq!(p.next_banner().expect("second banner").name, "Ach 2");
        p.banner_done();
        assert!(p.next_banner().is_none());
    }

    #[test]
    fn toast_announced_unlock_is_a_toast_not_a_banner() {
        let mut p = Presenter::new();
        p.push(&batch(vec![toast_unlock(1, Tier::Silver, 250)]), false, &[]);
        let toasts = p.next_toasts();
        assert_eq!(toasts.len(), 2);
        assert_eq!(toasts[0].tier, None);
        assert_eq!(toasts[1], Toast { amount: 250, label: "Ach 1".into(), notice: false, skill: false, tier: Some(Tier::Silver) });
        assert!(p.next_banner().is_none(), "a toast unlock gets no banner");

        p.set_dnd(true);
        p.push(&batch(vec![toast_unlock(2, Tier::Bronze, 100)]), false, &[]);
        assert!(p.next_toasts().is_empty(), "DND drops achievement toasts");
    }

    #[test]
    fn storm_counts_only_banner_unlocks() {
        let mut p = Presenter::new();
        let mut us: Vec<Unlock> = (1..=5).map(|i| toast_unlock(i, Tier::Bronze, 100)).collect();
        us.extend([unlock(6, Tier::Silver, 500), unlock(7, Tier::Silver, 500)]);
        p.push(&batch(us), false, &[]);
        let toasts = p.next_toasts();
        assert_eq!(toasts.len(), 14, "no storm summary toast: every gain stays a toast");
        assert_eq!(toasts.iter().filter(|t| t.tier == Some(Tier::Bronze)).count(), 5);
        let bs = drain(&mut p);
        assert_eq!(bs.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), vec!["Ach 6", "Ach 7"]);
        assert!(bs.iter().all(|b| b.kind == BannerKind::Achievement), "no storm summary");
    }

    #[test]
    fn higher_tiers_rank_first_in_collapse() {
        let mut p = Presenter::new();
        let us = vec![
            unlock(1, Tier::Gold, 1500),
            unlock(2, Tier::Gold, 1400),
            unlock(3, Tier::Gold, 1300),
            unlock(4, Tier::Silver, 900),
            unlock(5, Tier::Platinum, 100),
            unlock(6, Tier::Legendary, 50),
            unlock(7, Tier::Celestial, 10),
        ];
        p.push(&batch(us), false, &[]);
        let bs = drain(&mut p);
        let got: Vec<&str> = bs.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(&got[..3], &["Ach 7", "Ach 6", "Ach 5"]);
        assert_eq!(bs[3].kind, BannerKind::AwaySummary);
    }

    #[test]
    fn away_batch_caps_banners() {
        let mut p = Presenter::new();
        // Ascending size: bronze first, one gold last.
        let us = vec![
            unlock(1, Tier::Bronze, 100),
            unlock(2, Tier::Bronze, 200),
            unlock(3, Tier::Bronze, 250),
            unlock(4, Tier::Silver, 400),
            unlock(5, Tier::Silver, 500),
            unlock(6, Tier::Silver, 500),
            unlock(7, Tier::Gold, 1000),
        ];
        p.push(&batch(us), true, &[]);
        let toasts = p.next_toasts();
        let total = 7 * 10 + 100 + 200 + 250 + 400 + 500 + 500 + 1000;
        assert_eq!(toasts, vec![Toast { amount: total, label: AWAY_LABEL.into(), notice: false, skill: false, tier: None }]);

        let bs = drain(&mut p);
        assert_eq!(bs.len(), 4, "3 achievements + 1 summary");
        let top: Vec<&str> = bs[..3].iter().map(|b| b.name.as_str()).collect();
        // Gold, then silvers by xp desc with earliest ts breaking the tie.
        assert_eq!(top, vec!["Ach 7", "Ach 5", "Ach 6"]);
        assert!(bs[..3].iter().all(|b| b.kind == BannerKind::Achievement));
        let s = &bs[3];
        assert_eq!(s.kind, BannerKind::AwaySummary);
        assert_eq!(s.title, AWAY_TITLE);
        assert!(s.text.starts_with("…and 4 more achievements"), "{}", s.text);
        assert_eq!(s.text, "…and 4 more achievements, plus 950 exp.");
    }

    #[test]
    fn away_batch_without_overflow_has_no_summary() {
        let mut p = Presenter::new();
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100), unlock(2, Tier::Gold, 1000)]), true, &[]);
        assert_eq!(names(&mut p), vec!["Ach 2", "Ach 1"], "sorted, no summary");
        assert_eq!(p.next_toasts(), vec![Toast { amount: 20 + 1100, label: AWAY_LABEL.into(), notice: false, skill: false, tier: None }]);
    }

    #[test]
    fn live_storm_caps_and_sorts() {
        let mut p = Presenter::new();
        let us = vec![
            unlock(1, Tier::Bronze, 100),
            unlock(2, Tier::Silver, 500),
            unlock(3, Tier::Bronze, 300),
            unlock(4, Tier::Gold, 1000),
            unlock(5, Tier::Bronze, 250),
        ];
        p.push(&batch(us), false, &[]);
        let toasts = p.next_toasts();
        assert_eq!(toasts, vec![Toast { amount: 50 + 100 + 500 + 300 + 1000 + 250, label: String::new(), notice: false, skill: false, tier: None }]);
        let bs = drain(&mut p);
        let got: Vec<&str> = bs.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(&got[..3], &["Ach 4", "Ach 2", "Ach 3"]);
        assert_eq!(bs.len(), 4);
        assert_eq!(bs[3].kind, BannerKind::AwaySummary);
        assert_eq!(bs[3].title, STORM_TITLE);
        assert!(bs[3].text.starts_with("…and 2 more"), "{}", bs[3].text);
    }

    /// A new user's first event can unlock many achievements at once. Their first-time
    /// banners (`[announce] first_banner`) still collapse into one storm.
    #[test]
    fn many_first_time_banners_collapse_to_storm() {
        let rules = rpg_core::rules::Rules {
            list: (1..=5)
                .map(|i| {
                    rpg_core::rules::parse_rule(&format!(
                        "id=\"r{i}\"\nname=\"R{i}\"\ntier=\"bronze\"\nfallback=\"f\"\ntrigger=[\"commit\"]\nannounce=\"toast\"\nrepeatable=true"
                    ))
                    .unwrap()
                })
                .collect(),
            ..Default::default()
        };
        let store = rpg_core::store::Store::open_in_memory().unwrap();
        let cfg = rpg_core::config::Config::default();
        let tz = chrono::FixedOffset::east_opt(0).unwrap();
        let run = |secs| {
            let e = ev(secs);
            let o = rpg_core::engine::process(&store, &rules, &cfg, &e, &[], tz).unwrap();
            vec![(e, o)]
        };
        let mut p = Presenter::new();
        p.push(&run(0), false, &[]);
        let not_level_up = |bs: Vec<Banner>| bs.into_iter().filter(|b| b.kind != BannerKind::LevelUp).collect::<Vec<_>>();
        let bs = not_level_up(drain(&mut p));
        assert_eq!(bs.len(), 4, "3 biggest and a summary");
        assert_eq!(bs[3].title, STORM_TITLE);
        // The same five again are repeats: toasts, no banners.
        p.push(&run(60), false, &[]);
        assert!(not_level_up(drain(&mut p)).is_empty());
    }

    #[test]
    fn small_live_batch_not_collapsed() {
        let mut p = Presenter::new();
        let us = vec![unlock(1, Tier::Bronze, 100), unlock(2, Tier::Gold, 1000), unlock(3, Tier::Silver, 500)];
        p.push(&batch(us), false, &[]);
        assert_eq!(p.next_toasts().len(), 6);
        let bs = drain(&mut p);
        assert_eq!(bs.len(), 3, "no summary");
        let got: Vec<&str> = bs.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(got, vec!["Ach 1", "Ach 2", "Ach 3"], "FIFO, not sorted");
    }

    #[test]
    fn dnd_queues_banners_and_drops_toasts() {
        let mut p = Presenter::new();
        p.set_dnd(true);
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100)]), false, &[]);
        assert!(p.next_toasts().is_empty(), "toasts dropped under DND");
        assert!(p.next_banner().is_none(), "banners held under DND");
        p.set_dnd(false);
        assert!(p.next_toasts().is_empty(), "dropped toasts stay dropped");
        assert_eq!(p.next_banner().expect("released").name, "Ach 1");
    }

    #[test]
    fn dnd_on_drops_pending_toasts() {
        let mut p = Presenter::new();
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100)]), false, &[]);
        p.set_dnd(true);
        assert!(p.next_toasts().is_empty());
    }

    #[test]
    fn level_up_banner_after_achievements() {
        let mut p = Presenter::new();
        let mut b = batch(vec![unlock(1, Tier::Bronze, 250)]);
        // The level-up comes from the same event, listed before the unlock is shown.
        b[0].1.level_ups = vec![2];
        b.push((ev(5), Outcome { unlocks: vec![unlock(2, Tier::Bronze, 250)], ..Default::default() }));
        p.push(&b, false, &[]);
        let bs = drain(&mut p);
        let got: Vec<(BannerKind, &str)> = bs.iter().map(|b| (b.kind, b.name.as_str())).collect();
        assert_eq!(
            got,
            vec![(BannerKind::Achievement, "Ach 1"), (BannerKind::Achievement, "Ach 2"), (BannerKind::LevelUp, "Level 2")]
        );
        assert_eq!(bs[2].title, LEVEL_UP_TITLE);
        assert_eq!(bs[2].sound_key, SoundKey::LevelUp);
    }

    #[test]
    fn storm_level_ups_collapse_to_final_level() {
        let mut p = Presenter::new();
        let mut b = batch(vec![unlock(1, Tier::Bronze, 250), unlock(2, Tier::Bronze, 250)]);
        b[0].1.level_ups = vec![2, 3];
        b[1].1.level_ups = vec![4];
        p.push(&b, true, &[]);
        let level_ups: Vec<String> =
            drain(&mut p).into_iter().filter(|b| b.kind == BannerKind::LevelUp).map(|b| b.name).collect();
        assert_eq!(level_ups, vec!["Level 4"]);
    }

    #[test]
    fn empty_outcomes_produce_nothing() {
        let mut p = Presenter::new();
        p.push(&[(ev(0), Outcome::default()), (ev(1), Outcome::default())], true, &[]);
        assert!(p.next_toasts().is_empty());
        assert!(p.next_banner().is_none());
    }

    #[test]
    fn requeue_front_shows_again_first_with_its_text() {
        let mut p = Presenter::new();
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100), unlock(2, Tier::Bronze, 100)]), false, &[]);
        let mut b = p.next_banner().unwrap();
        b.text = "RESOLVED".into();
        b.text_ready = true;
        p.requeue_front(b);
        let again = p.next_banner().expect("no longer 'showing', so the head is available");
        assert_eq!((again.name.as_str(), again.text.as_str(), again.text_ready), ("Ach 1", "RESOLVED", true));
        p.banner_done();
        assert_eq!(p.next_banner().unwrap().name, "Ach 2");
    }

    #[test]
    fn confirm_show_requeues_when_dnd_came_on() {
        let mut p = Presenter::new();
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100)]), false, &[]);
        let b = p.next_banner().unwrap();
        p.set_dnd(true); // while the banner's text was resolving
        assert!(p.confirm_show(b).is_none(), "not shown under DND");
        assert!(p.next_banner().is_none());
        p.set_dnd(false);
        let b = p.next_banner().expect("released after DND");
        assert_eq!(b.name, "Ach 1");
        assert!(p.confirm_show(b).is_some(), "shown when DND is off");
    }

    #[test]
    fn ok_notice_is_a_toast_even_under_dnd() {
        let mut p = Presenter::new();
        p.set_dnd(true);
        p.notice(true, "Hooks installed", "git + Claude Code");
        assert_eq!(p.next_toasts(), vec![Toast { amount: 0, label: "Hooks installed".into(), notice: true, skill: false, tier: None }]);
        assert!(p.next_banner().is_none(), "success needs no banner");
    }

    #[test]
    fn failed_notice_banner_jumps_queue_and_ignores_dnd() {
        let mut p = Presenter::new();
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100), unlock(2, Tier::Bronze, 100)]), false, &[]);
        p.set_dnd(true);
        p.notice(false, "Hooks not installed", "includeIf sets core.hooksPath");
        let b = p.next_banner().expect("notice shows despite DND");
        assert_eq!((b.kind, b.name.as_str(), b.text.as_str()), (BannerKind::Notice, "Hooks not installed", "includeIf sets core.hooksPath"));
        assert!(b.text_ready);
        assert_eq!(b.sound_key, SoundKey::Silent);
        let b = p.confirm_show(b).expect("not requeued by DND");
        assert_eq!(b.kind, BannerKind::Notice);
        p.banner_done();
        assert!(p.next_banner().is_none(), "achievements still wait for DND");
    }

    #[test]
    fn test_achievement_jumps_queue_and_ignores_dnd() {
        let mut p = Presenter::new();
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100)]), false, &[]);
        p.set_dnd(true);
        p.test_achievement(Tier::Gold, Announce::Banner);
        let b = p.next_banner().expect("test shows despite DND");
        assert_eq!((b.kind, b.name.as_str(), b.tier), (BannerKind::TestAchievement, TEST_NAME, Some(Tier::Gold)));
        assert_eq!(b.title, ACHIEVEMENT_TITLE);
        assert!(b.text_ready && !b.text.is_empty(), "no flavor to resolve");
        assert_eq!(b.sound_key, SoundKey::Achievement { rule_id: String::new(), tier: Tier::Gold });
        let b = p.confirm_show(b).expect("not requeued by DND");
        assert_eq!(b.kind, BannerKind::TestAchievement);
        p.banner_done();
        assert!(p.next_banner().is_none(), "real achievements still wait for DND");
    }

    #[test]
    fn toast_test_achievement_is_a_tier_toast_even_under_dnd() {
        let mut p = Presenter::new();
        p.set_dnd(true);
        p.test_achievement(Tier::Bronze, Announce::Toast);
        assert_eq!(p.next_toasts(), vec![Toast { amount: 0, label: TEST_NAME.into(), notice: false, skill: false, tier: Some(Tier::Bronze) }]);
        assert!(p.next_banner().is_none(), "a toast test needs no banner");
    }

    #[test]
    fn dnd_backlog_collapse_keeps_test_achievement() {
        let mut p = Presenter::new();
        p.set_dnd(true);
        p.push(&batch((1..=5).map(|i| unlock(i, Tier::Bronze, 100)).collect()), false, &[]);
        p.test_achievement(Tier::Silver, Announce::Banner);
        p.set_dnd(false);
        assert_eq!(drain(&mut p)[0].kind, BannerKind::TestAchievement, "kept out of the storm");
    }

    #[test]
    fn dnd_backlog_collapse_keeps_notices_first() {
        let mut p = Presenter::new();
        p.set_dnd(true);
        let us = vec![unlock(1, Tier::Bronze, 100), unlock(2, Tier::Bronze, 200), unlock(3, Tier::Bronze, 300), unlock(4, Tier::Bronze, 400)];
        p.push(&batch(us), false, &[]);
        p.notice(false, "Hooks not removed", "not rpg's");
        // Queued behind a showing notice is fine too: take it, then release DND.
        let n = p.next_banner().expect("notice");
        p.banner_done();
        p.requeue_front(n);
        p.set_dnd(false);
        let bs = drain(&mut p);
        assert_eq!(bs[0].kind, BannerKind::Notice);
        assert_eq!(bs.len(), 1 + 3 + 1, "notice + 3 biggest + summary");
    }

    #[test]
    fn dnd_backlog_collapses_to_storm() {
        let mut p = Presenter::new();
        p.set_dnd(true);
        let mut b1 = batch(vec![unlock(1, Tier::Bronze, 100), unlock(2, Tier::Silver, 500)]);
        b1[1].1.level_ups = vec![2];
        p.push(&b1, false, &[]);
        let mut b2 = batch(vec![unlock(3, Tier::Gold, 1000), unlock(4, Tier::Bronze, 300), unlock(5, Tier::Bronze, 250)]);
        b2[2].1.level_ups = vec![3];
        p.push(&b2, false, &[]);
        p.set_dnd(false);
        let bs = drain(&mut p);
        let got: Vec<&str> = bs.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(got.len(), 5, "{got:?}");
        assert_eq!(&got[..3], &["Ach 3", "Ach 2", "Ach 4"]);
        assert_eq!(bs[3].kind, BannerKind::AwaySummary);
        assert_eq!(bs[3].title, STORM_TITLE);
        assert_eq!(bs[3].text, "…and 2 more achievements, plus 350 exp.");
        assert_eq!((bs[4].kind, got[4]), (BannerKind::LevelUp, "Level 3"));
    }

    #[test]
    fn dnd_backlog_folds_existing_summaries() {
        let mut p = Presenter::new();
        p.set_dnd(true);
        // An away batch already collapsed to 3 + "…and 1 more" (100 exp)...
        let us = vec![unlock(1, Tier::Bronze, 100), unlock(2, Tier::Bronze, 200), unlock(3, Tier::Bronze, 300), unlock(4, Tier::Bronze, 400)];
        p.push(&batch(us), true, &[]);
        // ...plus one live unlock: 4 achievement banners queued.
        p.push(&batch(vec![unlock(5, Tier::Gold, 1000)]), false, &[]);
        p.set_dnd(false);
        let bs = drain(&mut p);
        let got: Vec<&str> = bs.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(&got[..3], &["Ach 5", "Ach 4", "Ach 3"]);
        assert_eq!(bs.len(), 4);
        assert_eq!(bs[3].text, "…and 2 more achievements, plus 300 exp.");
    }

    fn offer(name: &str) -> Offer {
        Offer {
            quest_id: name.to_lowercase(),
            name: name.into(),
            tier: Tier::Gold,
            fallback: "FALLBACK".into(),
            flavor: rpg_core::rules::Flavor::Static,
            minutes: 15,
            step_labels: vec!["push".into(), "pr_opened".into()],
            xp: 400,
            multiplier: 1.5,
            next_multiplier: 2.0,
            reward: 600,
            passes: 1,
            max_passes: 3,
            has_github_step: true,
            trigger: ev(0),
            binding: Default::default(),
            steps: vec![],
            can_pass: true,
            drop_chance: 0.6,
            offer_seconds: 60,
        }
    }

    #[test]
    fn offer_jumps_the_banner_queue() {
        let mut p = Presenter::new();
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100), unlock(2, Tier::Bronze, 100)]), false, &[]);
        p.offer(7, offer("Ship It"));
        let b = p.next_banner().expect("offer first");
        assert_eq!((b.kind, b.name.as_str()), (BannerKind::QuestOffer, "Ship It"));
        assert_eq!(b.offer.as_ref().map(|(id, _)| *id), Some(7));
        assert_eq!(b.title, "◆ GOLD QUEST OFFERED ◆");
        assert_eq!(b.tier, Some(Tier::Gold));
        assert_eq!(b.sound_key, SoundKey::Silent, "offers make no sound");
        p.banner_done();
        assert_eq!(names(&mut p), vec!["Ach 1", "Ach 2"]);
    }

    #[test]
    fn choice_jumps_queue_with_every_offer() {
        let mut p = Presenter::new();
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100)]), false, &[]);
        let mut low = offer("Low");
        low.tier = Tier::Bronze;
        p.choice(7, vec![low, offer("Mid"), offer("High")]);
        let b = p.next_banner().unwrap();
        assert_eq!(b.kind, BannerKind::QuestChoice);
        assert_eq!(b.choices.len(), 3);
        assert_eq!(b.offer.as_ref().unwrap().0, 7);
        assert_eq!(b.name, "The Crossroads");
        assert_eq!(b.text, "3 roads, one horn. Pick fast.");
        assert_eq!(b.tier, Some(Tier::Gold));
        assert_eq!(b.sound_key, SoundKey::Silent);
        assert_eq!(p.confirm_show(b).map(|b| b.kind), Some(BannerKind::QuestChoice));
    }

    #[test]
    fn choice_dropped_under_dnd() {
        let mut p = Presenter::new();
        p.choice(7, vec![offer("A"), offer("B")]);
        assert_eq!(p.set_dnd(true), vec![7]);
        assert!(p.next_banner().is_none());
        p.set_dnd(false);
        assert!(p.next_banner().is_none());
        p.choice(8, vec![offer("A"), offer("B")]);
        let b = p.next_banner().unwrap();
        p.banner_done();
        p.set_dnd(true);
        assert!(p.confirm_show(b).is_none(), "dropped, not requeued");
        assert!(p.next_banner().is_none());
    }

    #[test]
    fn dnd_withdraws_queued_offer() {
        let mut p = Presenter::new();
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100)]), false, &[]);
        let shown = p.next_banner().unwrap(); // something is showing, so the rest wait
        p.push(&batch(vec![unlock(2, Tier::Bronze, 100)]), false, &[]);
        p.offer(7, offer("Ship It"));
        assert_eq!(p.set_dnd(true), vec![7], "the queued offer is reported withdrawn");
        p.requeue_front(shown);
        p.set_dnd(false);
        assert_eq!(names(&mut p), vec!["Ach 1", "Ach 2"], "achievements stay queued, the offer is gone");
    }

    #[test]
    fn withdraw_offer_removes_only_that_offer() {
        let mut p = Presenter::new();
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100)]), false, &[]);
        p.offer(7, offer("Ship It"));
        assert!(!p.withdraw_offer(8), "not queued");
        assert!(p.withdraw_offer(7));
        assert!(!p.withdraw_offer(7), "already gone");
        assert_eq!(names(&mut p), vec!["Ach 1"]);
    }

    #[test]
    fn offer_text_uses_fallback_until_resolved() {
        let mut p = Presenter::new();
        p.offer(7, offer("Ship It"));
        let mut b = p.next_banner().unwrap();
        assert_eq!((b.text.as_str(), b.text_ready), ("FALLBACK", false), "fallback shows until the flavor resolves");
        b.text = "RESOLVED".into();
        b.text_ready = true;
        p.requeue_front(b);
        let again = p.next_banner().unwrap();
        assert_eq!((again.text.as_str(), again.text_ready), ("RESOLVED", true));
    }

    #[test]
    fn confirm_show_drops_an_offer_when_dnd_came_on() {
        let mut p = Presenter::new();
        p.offer(7, offer("Ship It"));
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100)]), false, &[]);
        let b = p.next_banner().unwrap();
        assert!(p.set_dnd(true).is_empty(), "the offer was taken, not queued");
        assert!(p.confirm_show(b).is_none());
        p.set_dnd(false);
        assert_eq!(names(&mut p), vec!["Ach 1"], "the offer is not requeued");
    }

    #[test]
    fn dnd_backlog_of_three_not_collapsed() {
        let mut p = Presenter::new();
        p.set_dnd(true);
        p.push(&batch(vec![unlock(1, Tier::Bronze, 100), unlock(2, Tier::Gold, 1000)]), false, &[]);
        p.push(&batch(vec![unlock(3, Tier::Silver, 500)]), false, &[]);
        p.set_dnd(false);
        assert_eq!(names(&mut p), vec!["Ach 1", "Ach 2", "Ach 3"], "FIFO kept");
    }

    fn loot_ev(kind: EventKind, data: serde_json::Value) -> Event {
        Event::new(kind, Source::Git, None, data)
    }

    fn drop_ev(tier: &str) -> Event {
        loot_ev(EventKind::LootDropped, serde_json::json!({ "box_tier": tier, "source": "commit", "source_id": "x" }))
    }

    fn with_loot(events: Vec<Event>) -> Outcome {
        Outcome { loot_events: events, ..Default::default() }
    }

    fn item(id: &str, name: &str, fallback: Option<&str>) -> rpg_core::loot::ItemDef {
        rpg_core::loot::ItemDef {
            id: id.into(),
            name: name.into(),
            category: rpg_core::loot::Category::Consumable,
            tier: Tier::Bronze,
            flavor: String::new(),
            drops: vec![],
            effects: vec![],
            curse: vec![],
            curse_fallback: fallback.map(String::from),
            curse_flavor: rpg_core::rules::Flavor::Static,
            looks_like: None,
            upgrades_to: None,
            enabled: true,
        }
    }

    #[test]
    fn drops_fold_into_one_banner_after_achievements() {
        let mut p = Presenter::new();
        let mut b = batch(vec![unlock(1, Tier::Bronze, 100)]);
        b.push((ev(5), with_loot(vec![drop_ev("gold"), drop_ev("silver")])));
        p.push(&b, false, &[]);
        let banners = drain(&mut p);
        let kinds: Vec<_> = banners.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, vec![BannerKind::Achievement, BannerKind::Drop]);
        let d = &banners[1];
        assert_eq!(d.name, "2 boxes drop!");
        assert_eq!(d.tier, Some(Tier::Gold));
        assert_eq!(d.title, "✦ LOOT ✦");
        assert_eq!(d.sound_key, SoundKey::Loot);
        assert!(d.text_ready);
    }

    #[test]
    fn one_drop_names_its_box() {
        let mut p = Presenter::new();
        p.push(&[(ev(0), with_loot(vec![drop_ev("silver")]))], false, &[]);
        let b = drain(&mut p);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].name, "A Silver Box drops!");
        assert_eq!(b[0].text, "It's in your inventory. Open it on the character sheet.");
    }

    #[test]
    fn no_drop_banner_under_dnd() {
        let mut p = Presenter::new();
        p.set_dnd(true);
        p.push(&[(ev(0), with_loot(vec![drop_ev("gold")]))], false, &[]);
        p.set_dnd(false);
        assert!(drain(&mut p).is_empty());
    }

    #[test]
    fn dnd_removes_queued_drops() {
        let mut p = Presenter::new();
        p.push(&[(ev(0), with_loot(vec![drop_ev("gold")]))], false, &[]);
        p.set_dnd(true);
        p.set_dnd(false);
        assert!(drain(&mut p).is_empty());
    }

    #[test]
    fn curse_banner_names_true_item() {
        let mut p = Presenter::new();
        let e = loot_ev(EventKind::CurseRevealed, serde_json::json!({ "item_id": "jinxed_horn", "how": "used" }));
        let items = [item("jinxed_horn", "Jinxed Horn", Some("It was cursed all along."))];
        p.push(&[(ev(0), with_loot(vec![e]))], false, &items);
        let b = drain(&mut p);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].kind, BannerKind::Curse);
        assert_eq!(b[0].title, "✦ CURSED ✦");
        assert_eq!(b[0].name, "Jinxed Horn");
        assert_eq!(b[0].text, "It was cursed all along.");
        assert_eq!(b[0].tier, None);
        assert_eq!(b[0].sound_key, SoundKey::Silent);
    }

    #[test]
    fn curse_with_missing_def_is_unknown_relic() {
        let mut p = Presenter::new();
        let e = loot_ev(EventKind::CurseRevealed, serde_json::json!({ "item_id": "gone", "how": "used" }));
        p.push(&[(ev(0), with_loot(vec![e]))], false, &[]);
        let b = drain(&mut p);
        assert_eq!((b[0].name.as_str(), b[0].text.as_str()), ("Unknown relic", ""));
    }

    #[test]
    fn curse_waits_out_dnd_and_backlog_keeps_loot() {
        let mut p = Presenter::new();
        p.set_dnd(true);
        let e = loot_ev(EventKind::CurseRevealed, serde_json::json!({ "item_id": "gone", "how": "used" }));
        p.push(&[(ev(0), with_loot(vec![e]))], false, &[]);
        assert!(p.next_banner().is_none());
        p.set_dnd(false);
        assert_eq!(drain(&mut p).len(), 1);

        // A backlog collapse keeps curse banners.
        p.set_dnd(true);
        let mut b = batch((1..=5).map(|i| unlock(i, Tier::Bronze, 100)).collect());
        let e = loot_ev(EventKind::CurseRevealed, serde_json::json!({ "item_id": "gone", "how": "used" }));
        b.push((ev(9), with_loot(vec![e])));
        p.push(&b, false, &[]);
        p.set_dnd(false);
        assert!(drain(&mut p).iter().any(|b| b.kind == BannerKind::Curse));
    }
}
