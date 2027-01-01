//! CPU の割り当てを置いてよいかの判じ。
//!
//! 今の roster の判じ（`heavy permit`）と同じ結果にする:
//! - 時刻の重なる割り当てが無ければ置く。端が接するだけなら重ならない。
//! - 重なる割り当てが在れば置かない。ただし重ねてよい割り当て（軽い割り当てと、名指しの割り当て（`pair`））は、
//!   別の Key の重ねてよい割り当て 1 つとだけ重ねてよい（始まりの秒が同じ物とは重ねない）。重ねる時だけ load を見て、
//!   線以上なら置かない。相手の名指しの割り当てで軽い形の外の回が流れていて、その上限の終わりが置く物の始まりより後なら、
//!   置かない（`Running`）。
//! - 置かない時は、同じ長さの割り当てが入るいちばん早い始まりを返す。
//!
//! 時刻は Unix の秒。
use crate::lines::Lines;

/// 割り当ての種（何を流してよいか）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Cargo,
    Vitest,
    Playwright,
    Image,
    Script,
    Blender,
    /// 撮り（Chrome の写し）。撮りだけの軽い割り当てに書く種で、回数には数えない（[`Kind::counts_runs`]）。
    Shot,
}

impl Kind {
    /// 全ての種。
    pub const ALL: [Kind; 7] = [
        Kind::Cargo,
        Kind::Vitest,
        Kind::Playwright,
        Kind::Image,
        Kind::Script,
        Kind::Blender,
        Kind::Shot,
    ];

    /// 軽い割り当てに書ける種か。
    pub fn is_light(self) -> bool {
        matches!(
            self,
            Kind::Cargo | Kind::Vitest | Kind::Playwright | Kind::Shot
        )
    }

    /// 割り当ての回数（`runs`・`per30`）に数える回の種か。撮りは数えない。
    pub fn counts_runs(self) -> bool {
        self != Kind::Shot
    }

    /// 記録と API の字。
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Cargo => "cargo",
            Kind::Vitest => "vitest",
            Kind::Playwright => "playwright",
            Kind::Image => "image",
            Kind::Script => "script",
            Kind::Blender => "blender",
            Kind::Shot => "shot",
        }
    }

    /// 字から読む。知らない字は `None`。
    pub fn parse(text: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// 置いてある割り当てのうち、判じに使う欄。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub id: i64,
    pub key: String,
    /// 始まり（Unix の秒）。
    pub from: i64,
    /// いつまで（Unix の秒）。新しく回を始めるのを止める時刻。
    pub until: i64,
    pub light: bool,
    /// 名指しの割り当て（環境の受け持ちが、重なる間は軽い形で流す条件で、重ねてよいと名指した割り当て。local-91 の C）。
    pub pair: bool,
    /// 種の欄（空なら、種を絞らない）。
    pub kinds: Vec<Kind>,
    /// いつまでの後も、流れている回が在るので空けない時刻（Unix の秒）。無ければ、いつまでで空く。
    pub held_until: Option<i64>,
    /// この割り当ての内で流れている、軽い形の外の回の上限の終わり（Unix の秒。いちばん遅い物）。無ければ `None`。
    pub unshaped_until: Option<i64>,
}

impl Slot {
    /// 重ねてよい割り当てか（軽い割り当てか名指しの割り当て）。
    pub fn joinable(&self) -> bool {
        self.light || self.pair
    }

    /// ほかの割り当てに空ける時刻: いつまでと、空けない時刻の、遅い方。名指しの割り当てでは、流れている軽い形の外の回の
    /// 上限の終わりも入れる（いつまでちょうどからの割り当ても、縛りの無い回の上には置かない。local-91 の review-11 の 1。
    /// 名指しの無い割り当ての回は、いつまでの後に空けない時刻で見る）。
    pub fn end(&self) -> i64 {
        let unshaped = self.unshaped_until.filter(|_| self.pair);
        [self.held_until, unshaped]
            .into_iter()
            .flatten()
            .fold(self.until, i64::max)
    }
}

/// 置きたい割り当て。
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub key: String,
    pub what: String,
    pub minutes: i64,
    /// 始まり（Unix の秒）。無ければ今。
    pub start: Option<i64>,
    pub light: bool,
    /// 名指しの割り当て（[`Slot::pair`]）。
    pub pair: bool,
    pub raw: bool,
    pub holds_pushes: bool,
    pub kinds: Vec<Kind>,
    pub runs: Option<i64>,
    pub per30: Option<i64>,
    /// 呼ぶ側が読んだ 1 分の load。軽い割り当てを重ねる時にだけ使う。
    pub load1: Option<f64>,
}

/// 受けない頼み（引数の誤り）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused(pub String);

/// 判じの結果。
#[derive(Clone, Debug, PartialEq)]
pub enum Placed {
    /// 置いてよい。
    Yes { from: i64, until: i64 },
    /// 時刻の重なる割り当てが在る。`holding` は重なる割り当ての番号、`free` はいちばん早い始まり。
    Busy { holding: Vec<i64>, free: i64 },
    /// 軽い割り当ての 2 つ目で、load が線以上。
    Load { holding: Vec<i64>, load1: f64 },
    /// 重ねてよい形だが、相手の名指しの割り当てで軽い形の外の回が流れていて、その上限の終わり（`free`）が始まりより後。
    Running { holding: Vec<i64>, free: i64 },
}

impl Ask {
    /// 重ねてよい割り当てか（軽い割り当てか名指しの割り当て）。
    pub fn joinable(&self) -> bool {
        self.light || self.pair
    }
}

/// 頼みの形を見る（判じの前）。
/// Key と「何を」の形（割り当ての記録の 1 行に書ける字か）。判じないで入れる記録にも当てる。
pub fn check_names(key: &str, what: &str) -> Result<(), Refused> {
    if key.is_empty() || key.chars().any(|c| c.is_whitespace() || c == '|') {
        return Err(Refused(
            "key は、空白と | を含まない 1 字以上の字にする".to_owned(),
        ));
    }
    if what.trim().is_empty() || what.contains(['\n', '\r']) || what.contains(" | ") {
        return Err(Refused(
            "what は、「 | 」と改行を含まない 1 行にする".to_owned(),
        ));
    }
    Ok(())
}

pub fn check(ask: &Ask, lines: &Lines) -> Result<(), Refused> {
    let refuse = |message: String| Err(Refused(message));
    check_names(&ask.key, &ask.what)?;
    if ask.minutes < 1 || ask.minutes > i64::from(lines.max_minutes) {
        return refuse(format!("minutes は 1 から {} まで", lines.max_minutes));
    }
    for (name, value) in [("runs", ask.runs), ("per30", ask.per30)] {
        if value.is_some_and(|v| v < 1 || v > i64::from(lines.max_runs)) {
            return refuse(format!("{name} は 1 から {} まで", lines.max_runs));
        }
    }
    if let (Some(runs), Some(per30)) = (ask.runs, ask.per30)
        && per30 > runs
    {
        return refuse("per30 は runs 以下にする".to_owned());
    }
    if ask.light {
        if ask.kinds.is_empty() || !ask.kinds.iter().all(|kind| kind.is_light()) {
            return refuse(
                "軽い割り当て（light）は種が要り、種は cargo・vitest・playwright・shot だけ"
                    .to_owned(),
            );
        }
        if ask.raw || ask.holds_pushes {
            return refuse("軽い割り当て（light）は raw・holdsPushes と並べない".to_owned());
        }
    }
    if ask.pair {
        if ask.light {
            return refuse("名指し（pair）と軽い割り当て（light）は並べない（軽い割り当ては初めから重ねてよい）".to_owned());
        }
        if ask.kinds.is_empty() || !ask.kinds.iter().all(|kind| kind.is_light()) {
            return refuse(
                "名指しの割り当て（pair）は種が要り、種は cargo・vitest・playwright・shot だけ"
                    .to_owned(),
            );
        }
        if ask.raw || ask.holds_pushes {
            return refuse("名指しの割り当て（pair）は raw・holdsPushes と並べない".to_owned());
        }
    }
    Ok(())
}

/// 今 `now` に、効いている割り当て `live`（消していなくて、空ける時刻（[`Slot::end`]）が今より後の物）の上へ `ask` を置いてよいか。
pub fn place(now: i64, live: &[Slot], ask: &Ask, lines: &Lines) -> Result<Placed, Refused> {
    check(ask, lines)?;
    let start = ask.start.unwrap_or(now);
    if start < now {
        return Err(Refused("start が今より前".to_owned()));
    }
    if start > now + i64::from(lines.max_ahead_hours) * 3600 {
        return Err(Refused(format!(
            "start は今から {} 時間まで",
            lines.max_ahead_hours
        )));
    }
    let length = ask.minutes * 60;
    let live: Vec<&Slot> = live.iter().filter(|slot| slot.end() > now).collect();
    let holding = overlapping(&live, start, length);
    let ids = || holding.iter().map(|slot| slot.id).collect::<Vec<_>>();
    if holding.is_empty() {
        return Ok(yes(start, length));
    }
    if !(ask.joinable() && joins_light(&holding, ask, start, lines)) {
        return Ok(Placed::Busy {
            holding: ids(),
            free: next_free(&live, ask, start, length, lines),
        });
    }
    // 相手の名指しの割り当てで、軽い形の外の回が流れていて、その上限の終わりが始まりより後なら、置かない
    // （縛りの無い回の上に 2 つ目を置かない。load は低いままなので「混んでいる」にしない）。
    if let Some(free) = holding
        .iter()
        .filter_map(|slot| slot.unshaped_until)
        .filter(|until| *until > start)
        .max()
    {
        return Ok(Placed::Running {
            holding: ids(),
            free,
        });
    }
    let Some(load1) = ask.load1.filter(|load| load.is_finite() && *load >= 0.0) else {
        return Err(Refused(
            "重ねてよい割り当てを重ねる時は、load1（host で読んだ 1 分の load）が要る".to_owned(),
        ));
    };
    if load1 >= f64::from(lines.light_load) {
        return Ok(Placed::Load {
            holding: ids(),
            load1,
        });
    }
    Ok(yes(start, length))
}

fn yes(start: i64, length: i64) -> Placed {
    Placed::Yes {
        from: start,
        until: start + length,
    }
}

/// 始まり `start`・長さ `length` と時刻の重なる割り当て。端が接するだけなら重ならない。
fn overlapping<'a>(live: &[&'a Slot], start: i64, length: i64) -> Vec<&'a Slot> {
    live.iter()
        .copied()
        .filter(|slot| slot.from < start + length && slot.end() > start)
        .collect()
}

/// 重ねてよい割り当て `ask` を、重なる割り当て `holding` に重ねてよいか: 重なるのが上限より 1 つ少なく、
/// どれも重ねてよい割り当てで、Key が違い、始まりの秒が違い、撮りと playwright の組でない。
fn joins_light(holding: &[&Slot], ask: &Ask, start: i64, lines: &Lines) -> bool {
    holding.len() + 1 == lines.light_max as usize
        && holding.iter().all(|slot| {
            slot.joinable()
                && slot.key != ask.key
                && slot.from != start
                && !chrome_clash(&slot.kinds, &ask.kinds)
        })
}

/// 撮りだけの割り当て（種 shot）と playwright の割り当ての組か。どちらも Chrome を起こし、GPU は load に出ないので重ねない
/// （共通の DevOps の線）。ほかの種の軽い割り当ての内の撮りは、ここでは見ない。
fn chrome_clash(a: &[Kind], b: &[Kind]) -> bool {
    let has = |kinds: &[Kind], kind: Kind| kinds.contains(&kind);
    (has(a, Kind::Shot) && has(b, Kind::Playwright))
        || (has(a, Kind::Playwright) && has(b, Kind::Shot))
}

/// 同じ長さの割り当てが入る、いちばん早い始まり。候補は、効いている割り当てのいつまでと、
/// 重ねてよい割り当てなら、重ねてよい割り当ての始まりの 1 秒後。どれも入らなければ `start`。
fn next_free(live: &[&Slot], ask: &Ask, start: i64, length: i64, lines: &Lines) -> i64 {
    let mut candidates: Vec<i64> = live.iter().map(|slot| slot.end()).collect();
    if ask.joinable() {
        candidates.extend(
            live.iter()
                .filter(|slot| slot.joinable())
                .map(|slot| slot.from + 1),
        );
    }
    candidates.retain(|at| *at > start);
    candidates.sort_unstable();
    candidates
        .into_iter()
        .find(|at| {
            let holding = overlapping(live, *at, length);
            holding.is_empty() || (ask.joinable() && joins_light(&holding, ask, *at, lines))
        })
        .unwrap_or(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines::tests::lines;

    const NOW: i64 = 1_000_000;

    fn ask(key: &str, minutes: i64) -> Ask {
        Ask {
            key: key.to_owned(),
            what: "cargo test（3 回まで）".to_owned(),
            minutes,
            start: None,
            light: false,
            pair: false,
            raw: false,
            holds_pushes: false,
            kinds: Vec::new(),
            runs: None,
            per30: None,
            load1: None,
        }
    }

    fn light(key: &str, minutes: i64, load1: Option<f64>) -> Ask {
        Ask {
            light: true,
            kinds: vec![Kind::Cargo],
            load1,
            ..ask(key, minutes)
        }
    }

    fn slot(id: i64, key: &str, from: i64, minutes: i64, light: bool) -> Slot {
        Slot {
            id,
            key: key.to_owned(),
            from,
            until: from + minutes * 60,
            light,
            pair: false,
            kinds: Vec::new(),
            held_until: None,
            unshaped_until: None,
        }
    }

    fn named(key: &str, minutes: i64, load1: Option<f64>) -> Ask {
        Ask {
            pair: true,
            kinds: vec![Kind::Cargo],
            load1,
            ..ask(key, minutes)
        }
    }

    fn pair_slot(id: i64, key: &str, from: i64, minutes: i64) -> Slot {
        Slot {
            pair: true,
            kinds: vec![Kind::Cargo],
            ..slot(id, key, from, minutes, false)
        }
    }

    #[test]
    fn 名指しの割り当ては_軽い割り当てか名指しの割り当て_1_つと重ねる_名指しの無い割り当てとは重ねない()
     {
        let on_light = [slot(1, "member-a", NOW - 60, 30, true)];
        assert!(matches!(
            place(NOW, &on_light, &named("member-b", 30, Some(3.0)), &lines()),
            Ok(Placed::Yes { .. })
        ));
        let on_pair = [pair_slot(1, "member-a", NOW - 60, 30)];
        assert!(matches!(
            place(NOW, &on_pair, &named("member-b", 30, Some(3.0)), &lines()),
            Ok(Placed::Yes { .. })
        ));
        assert!(matches!(
            place(NOW, &on_pair, &light("member-b", 30, Some(3.0)), &lines()),
            Ok(Placed::Yes { .. })
        ));
        let on_heavy = [slot(1, "member-a", NOW - 60, 30, false)];
        assert!(matches!(
            place(NOW, &on_heavy, &named("member-b", 30, Some(3.0)), &lines()),
            Ok(Placed::Busy { .. })
        ));
        // 名指しの無い割り当ては、名指しの割り当ての上にも重ねない。
        assert!(matches!(
            place(NOW, &on_pair, &ask("member-b", 30), &lines()),
            Ok(Placed::Busy { .. })
        ));
        // 重ねる時は load を見る。
        assert!(matches!(
            place(NOW, &on_pair, &named("member-b", 30, Some(25.0)), &lines()),
            Ok(Placed::Load { .. })
        ));
    }

    #[test]
    fn 相手の名指しの割り当てで軽い形の外の回が流れていれば_その上限の終わりまで置かない() {
        let mut held = pair_slot(1, "member-a", NOW - 600, 60);
        held.unshaped_until = Some(NOW + 1800);
        assert_eq!(
            place(
                NOW,
                &[held.clone()],
                &light("member-b", 20, Some(3.0)),
                &lines()
            ),
            Ok(Placed::Running {
                holding: vec![1],
                free: NOW + 1800
            })
        );
        // 上限の終わりより後に始める物は置く。
        let later = Ask {
            start: Some(NOW + 1800),
            ..light("member-b", 20, Some(3.0))
        };
        assert!(matches!(
            place(NOW, &[held], &later, &lines()),
            Ok(Placed::Yes { .. })
        ));
        // いつまで（10 分後）ちょうどから置く物も、回の上限の終わりまでは置かない（review-11 の 1）。
        let mut short = pair_slot(1, "member-a", NOW - 600, 20);
        short.unshaped_until = Some(NOW + 1800);
        let at_until = Ask {
            start: Some(NOW + 600),
            ..light("member-b", 20, Some(3.0))
        };
        assert_eq!(
            place(NOW, &[short], &at_until, &lines()),
            Ok(Placed::Running {
                holding: vec![1],
                free: NOW + 1800
            })
        );
    }

    #[test]
    fn 名指しは種が要り_軽い種だけ_軽い割り当て_raw_holds_pushes_と並べない() {
        let refused = |ask: Ask| place(NOW, &[], &ask, &lines()).is_err();
        assert!(refused(Ask {
            kinds: Vec::new(),
            ..named("member-a", 30, None)
        }));
        assert!(refused(Ask {
            kinds: vec![Kind::Image],
            ..named("member-a", 30, None)
        }));
        assert!(refused(Ask {
            light: true,
            ..named("member-a", 30, None)
        }));
        assert!(refused(Ask {
            raw: true,
            ..named("member-a", 30, None)
        }));
        assert!(!refused(named("member-a", 30, None)));
    }

    fn with_kinds(mut slot: Slot, kinds: Vec<Kind>) -> Slot {
        slot.kinds = kinds;
        slot
    }

    #[test]
    fn 割り当てが無ければ置く() {
        assert_eq!(
            place(NOW, &[], &ask("member-a", 30), &lines()),
            Ok(Placed::Yes {
                from: NOW,
                until: NOW + 1800
            })
        );
    }

    #[test]
    fn 時刻の重なる割り当てが在れば待たせ_空く始まりを出す() {
        let live = [slot(1, "member-a", NOW - 600, 30, false)];
        assert_eq!(
            place(NOW, &live, &ask("member-b", 20), &lines()),
            Ok(Placed::Busy {
                holding: vec![1],
                free: NOW + 1200
            })
        );
    }

    #[test]
    fn 過ぎた割り当ては数えない() {
        let live = [slot(1, "member-a", NOW - 3600, 30, false)];
        assert!(matches!(
            place(NOW, &live, &ask("member-b", 20), &lines()),
            Ok(Placed::Yes { .. })
        ));
    }

    #[test]
    fn 端が接するだけなら重ならない() {
        // 前の割り当てのいつまでと同じ秒に始める。
        let live = [slot(1, "member-a", NOW - 1800, 30, false)];
        assert!(matches!(
            place(NOW, &live, &ask("member-b", 20), &lines()),
            Ok(Placed::Yes { .. })
        ));
        // 先の割り当ての始まりと同じ秒に終わる。
        let live = [slot(1, "member-a", NOW + 1200, 30, false)];
        assert!(matches!(
            place(NOW, &live, &ask("member-b", 20), &lines()),
            Ok(Placed::Yes { .. })
        ));
    }

    #[test]
    fn 先の割り当ての間の空きに入らなければ_その後を出す() {
        // 今から 10 分の空きの後に 30 分の割り当て。20 分は入らない。
        let live = [slot(1, "member-a", NOW + 600, 30, false)];
        assert_eq!(
            place(NOW, &live, &ask("member-b", 20), &lines()),
            Ok(Placed::Busy {
                holding: vec![1],
                free: NOW + 600 + 1800
            })
        );
        // 10 分なら入る。
        assert!(matches!(
            place(NOW, &live, &ask("member-b", 10), &lines()),
            Ok(Placed::Yes { .. })
        ));
    }

    #[test]
    fn 先の始まりを名指して置く_前と二十四時間より先は断る() {
        let mut a = ask("member-a", 30);
        a.start = Some(NOW + 3600);
        assert_eq!(
            place(NOW, &[], &a, &lines()),
            Ok(Placed::Yes {
                from: NOW + 3600,
                until: NOW + 5400
            })
        );
        a.start = Some(NOW);
        assert!(place(NOW, &[], &a, &lines()).is_ok());
        a.start = Some(NOW - 1);
        assert!(place(NOW, &[], &a, &lines()).is_err());
        a.start = Some(NOW + 24 * 3600);
        assert!(place(NOW, &[], &a, &lines()).is_ok());
        a.start = Some(NOW + 24 * 3600 + 1);
        assert!(place(NOW, &[], &a, &lines()).is_err());
    }

    #[test]
    fn 軽い割り当ては_別の_key_の軽い割り当て一つと重ねる() {
        let live = [slot(1, "member-a", NOW - 60, 30, true)];
        assert!(matches!(
            place(NOW, &live, &light("member-b", 20, Some(5.0)), &lines()),
            Ok(Placed::Yes { .. })
        ));
    }

    #[test]
    fn 軽い割り当ても_同じ_key_重い割り当て_三つ目とは重ねない() {
        // 同じ Key。
        let live = [slot(1, "member-a", NOW - 60, 30, true)];
        assert!(matches!(
            place(NOW, &live, &light("member-a", 20, Some(5.0)), &lines()),
            Ok(Placed::Busy { .. })
        ));
        // 重い割り当てと。
        let live = [slot(1, "member-a", NOW - 60, 30, false)];
        assert!(matches!(
            place(NOW, &live, &light("member-b", 20, Some(5.0)), &lines()),
            Ok(Placed::Busy { .. })
        ));
        // 3 つ目。
        let live = [
            slot(1, "member-a", NOW - 60, 30, true),
            slot(2, "member-b", NOW - 30, 30, true),
        ];
        assert_eq!(
            place(NOW, &live, &light("member-c", 20, Some(5.0)), &lines()),
            Ok(Placed::Busy {
                holding: vec![1, 2],
                // 1 つ目が終わる時刻（2 つ目とは重ねてよい）。
                free: NOW - 60 + 1800
            })
        );
        // 重い頼みは、軽い割り当てとも重ねない。
        let live = [slot(1, "member-a", NOW - 60, 30, true)];
        assert!(matches!(
            place(NOW, &live, &ask("member-b", 20), &lines()),
            Ok(Placed::Busy { .. })
        ));
    }

    #[test]
    fn 始まりの秒が同じ軽い割り当てとは重ねず_一秒後を出す() {
        let live = [slot(1, "member-a", NOW, 30, true)];
        assert_eq!(
            place(NOW, &live, &light("member-b", 20, Some(5.0)), &lines()),
            Ok(Placed::Busy {
                holding: vec![1],
                free: NOW + 1
            })
        );
    }

    #[test]
    fn 二つ目の軽い割り当ては_load_が線以上なら待たせる() {
        let live = [slot(1, "member-a", NOW - 60, 30, true)];
        assert_eq!(
            place(NOW, &live, &light("member-b", 20, Some(20.0)), &lines()),
            Ok(Placed::Load {
                holding: vec![1],
                load1: 20.0
            })
        );
        assert!(matches!(
            place(NOW, &live, &light("member-b", 20, Some(19.99)), &lines()),
            Ok(Placed::Yes { .. })
        ));
        // 重ねる時に load が無ければ断る（見ずに置かない）。
        assert!(place(NOW, &live, &light("member-b", 20, None), &lines()).is_err());
    }

    #[test]
    fn 一つ目の軽い割り当ては_load_を見ない() {
        assert!(matches!(
            place(NOW, &[], &light("member-a", 20, None), &lines()),
            Ok(Placed::Yes { .. })
        ));
        assert!(matches!(
            place(NOW, &[], &light("member-a", 20, Some(99.0)), &lines()),
            Ok(Placed::Yes { .. })
        ));
    }

    #[test]
    fn 頼みの形の誤りを断る() {
        let l = lines();
        let bad = |change: fn(&mut Ask)| {
            let mut a = ask("member-a", 30);
            change(&mut a);
            check(&a, &l).is_err()
        };
        assert!(bad(|a| a.key = String::new()));
        assert!(bad(|a| a.key = "member a".to_owned()));
        assert!(bad(|a| a.key = "member|a".to_owned()));
        assert!(bad(|a| a.what = " ".to_owned()));
        assert!(bad(|a| a.what = "x | y".to_owned()));
        assert!(bad(|a| a.what = "x\ny".to_owned()));
        assert!(bad(|a| a.minutes = 0));
        assert!(bad(|a| a.minutes = 61));
        assert!(bad(|a| a.runs = Some(0)));
        assert!(bad(|a| a.per30 = Some(100)));
        assert!(bad(|a| {
            a.runs = Some(3);
            a.per30 = Some(4);
        }));
        // 軽い割り当て: 種が無い・軽くない種・印と並べる。
        assert!(bad(|a| a.light = true));
        assert!(bad(|a| {
            a.light = true;
            a.kinds = vec![Kind::Image];
        }));
        assert!(bad(|a| {
            a.light = true;
            a.kinds = vec![Kind::Vitest];
            a.raw = true;
        }));
        // 受ける形。
        assert!(!bad(|a| a.key = "member-a#1".to_owned()));
        assert!(!bad(|a| a.minutes = 60));
        assert!(!bad(|a| {
            a.runs = Some(99);
            a.per30 = Some(99);
        }));
        assert!(!bad(|a| a.per30 = Some(5)));
        // 撮りだけの軽い割り当て（local-91 の B-2）。
        assert!(!bad(|a| {
            a.light = true;
            a.kinds = vec![Kind::Shot];
        }));
    }

    #[test]
    fn 撮りの割り当ては軽い割り当てと重ねるが_playwright_の割り当てとは重ねない() {
        let shot = Ask {
            kinds: vec![Kind::Shot],
            ..light("member-b", 10, Some(5.0))
        };
        let cargo = [with_kinds(
            slot(1, "member-a", NOW - 60, 20, true),
            vec![Kind::Cargo],
        )];
        assert_eq!(
            place(NOW, &cargo, &shot, &lines()),
            Ok(Placed::Yes {
                from: NOW,
                until: NOW + 600
            })
        );
        let playwright = [with_kinds(
            slot(1, "member-a", NOW - 60, 20, true),
            vec![Kind::Playwright],
        )];
        assert!(matches!(
            place(NOW, &playwright, &shot, &lines()),
            Ok(Placed::Busy { .. })
        ));
        // 向きを替えても同じ（playwright の頼みを、撮りの割り当てに重ねない）。
        let shots = [with_kinds(
            slot(1, "member-a", NOW - 60, 20, true),
            vec![Kind::Shot],
        )];
        let pw = Ask {
            kinds: vec![Kind::Playwright],
            ..light("member-b", 10, Some(5.0))
        };
        assert!(matches!(
            place(NOW, &shots, &pw, &lines()),
            Ok(Placed::Busy { .. })
        ));
    }

    #[test]
    fn 撮りは回数に数えない種() {
        assert!(!Kind::Shot.counts_runs());
        assert!(Kind::Shot.is_light());
        assert!(
            Kind::ALL
                .iter()
                .filter(|k| **k != Kind::Shot)
                .all(|k| k.counts_runs())
        );
    }

    #[test]
    fn 種の字を読む() {
        for kind in Kind::ALL {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(Kind::parse("container"), None);
    }

    #[test]
    fn 流れている回が在る割り当ては_いつまでの後も_空けない時刻まで重なる() {
        // 30 分前に始まり、いつまでを過ぎた割り当て。流れている回が在るので、20 分後まで空けない。
        let mut over = slot(1, "member-a", NOW - 3600, 30, false);
        over.held_until = Some(NOW + 1200);
        let live = [over.clone()];
        assert_eq!(
            place(NOW, &live, &ask("member-b", 10), &lines()),
            Ok(Placed::Busy {
                holding: vec![1],
                free: NOW + 1200
            })
        );
        // 空けない時刻が無ければ（回が終わった・上限を越えた）、いつまでで空いている。
        over.held_until = None;
        assert!(matches!(
            place(NOW, &[over], &ask("member-b", 10), &lines()),
            Ok(Placed::Yes { .. })
        ));
    }
}
