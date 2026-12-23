//! 查询与排序。索引扫描和界面不在这个 crate 里。

mod custom;
pub use custom::{
    accept_path, custom_id, decode_custom_paths, encode_custom_paths, host_os, is_elf, is_macho,
    is_pe, list_viewport, max_list_px, merge_installed, normalize_dropped_path, split_command_args,
    CustomCatalog, CustomEntry, HostOs, LAUNCHER_TOP_RATIO, MAX_SEARCH_RESULTS,
};

use std::collections::HashMap;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use pinyin::ToPinyin;

/// 程序稳定 ID。Win32 与打包应用的具体格式由平台索引器生成。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AppId(pub String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchKeys {
    pub title_folded: String,
    pub exe_folded: String,
    pub pinyin_full: String,
    pub pinyin_initials: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppRecord {
    pub id: AppId,
    pub title: String,
    pub keys: MatchKeys,
    pub subtitle: String,
    pub launch_file: String,
    pub launch_args: String,
    /// 快捷方式记录的起始位置。为空时用目标所在目录。
    pub launch_dir: String,
    pub can_elevate: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryScore {
    pub launches_30d: u32,
    pub last_launched_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub records: Vec<AppRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryHit {
    pub id: AppId,
    pub score: i64,
}

const TITLE_WEIGHT: i64 = 1000;
const PINYIN_WEIGHT: i64 = 920;
const EXE_WEIGHT: i64 = 840;
const INITIALS_WEIGHT: i64 = 720;
const EXACT_BONUS: i64 = 200;
const HISTORY_CAP: i64 = 240;
const TEN_MINUTES_MS: u64 = 10 * 60 * 1000;
const ONE_DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// 用显示名和可执行文件名生成匹配键。拼音只收录汉字。
pub fn keys_from_names(title: &str, executable_name: &str) -> MatchKeys {
    let mut pinyin_full = String::new();
    let mut pinyin_initials = String::new();
    for ch in title.chars() {
        let Some(syllable) = ch.to_pinyin() else {
            continue;
        };
        let plain = syllable.plain();
        pinyin_full.push_str(plain);
        if let Some(initial) = plain.chars().next() {
            pinyin_initials.push(initial);
        }
    }
    MatchKeys {
        title_folded: fold_key(title),
        exe_folded: fold_key(executable_name),
        pinyin_full,
        pinyin_initials,
    }
}

/// 忽略大小写、多余空白和商标符，供索引期生成匹配键、查询期折叠输入。
pub fn fold_key(input: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in input.chars() {
        if matches!(ch, '\u{2122}' | '\u{00AE}' | '\u{00A9}') {
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        for lower in ch.to_lowercase() {
            out.push(lower);
        }
    }
    out
}

/// 空查询或纯空白返回空列表。每个词都必须命中同一个字段。
pub fn search(
    snapshot: &Snapshot,
    history: &HashMap<AppId, HistoryScore>,
    query: &str,
    limit: usize,
    now_ms: u64,
) -> Vec<QueryHit> {
    SearchSession::default().search(snapshot, history, query, limit, now_ms)
}

pub struct SearchSession {
    matcher: Matcher,
    buffer: Vec<char>,
}

impl Default for SearchSession {
    fn default() -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT),
            buffer: Vec::new(),
        }
    }
}

impl SearchSession {
    pub fn search(
        &mut self,
        snapshot: &Snapshot,
        history: &HashMap<AppId, HistoryScore>,
        query: &str,
        limit: usize,
        now_ms: u64,
    ) -> Vec<QueryHit> {
        let folded = fold_key(query);
        if folded.is_empty() || limit == 0 {
            return Vec::new();
        }

        let pattern = Pattern::parse(&folded, CaseMatching::Ignore, Normalization::Never);
        let mut hits = Vec::new();

        for record in &snapshot.records {
            let Some(match_score) =
                best_field_score(&pattern, &record.keys, &mut self.matcher, &mut self.buffer)
            else {
                continue;
            };
            let mut score = match_score;
            if folded == record.keys.title_folded || folded == record.keys.exe_folded {
                // 匹配分已经乘过字段权重（含 1000）。完全相等要盖过“更长标题里的一段命中”，
                // 同时仍远小于一个完全不同字段的高分差距被历史分翻转的风险：历史上限只有 240。
                score += EXACT_BONUS * 1000;
            }
            score += history_bonus(history.get(&record.id), now_ms);
            hits.push((
                QueryHit {
                    id: record.id.clone(),
                    score,
                },
                record.keys.title_folded.as_str(),
            ));
        }

        hits.sort_by(|left, right| {
            right
                .0
                .score
                .cmp(&left.0.score)
                .then_with(|| left.1.cmp(right.1))
        });
        hits.truncate(limit);
        hits.into_iter().map(|(hit, _)| hit).collect()
    }
}

fn best_field_score(
    pattern: &Pattern,
    keys: &MatchKeys,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
) -> Option<i64> {
    let fields = [
        (keys.title_folded.as_str(), TITLE_WEIGHT),
        (keys.pinyin_full.as_str(), PINYIN_WEIGHT),
        (keys.exe_folded.as_str(), EXE_WEIGHT),
        (keys.pinyin_initials.as_str(), INITIALS_WEIGHT),
    ];
    let mut best = None;
    for (field, weight) in fields {
        if field.is_empty() {
            continue;
        }
        let haystack = Utf32Str::new(field, buf);
        if let Some(raw) = pattern.score(haystack, matcher) {
            let weighted = raw as i64 * weight;
            best = Some(best.map_or(weighted, |current: i64| current.max(weighted)));
        }
    }
    best
}

/// 系统使用记录或本机启动记录，用来给索引里已有的程序加分。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageMark {
    pub launches: u32,
    pub last_launched_ms: u64,
    /// 小写的可执行路径，或 `pkg:` 加小写的应用用户模型 ID。
    pub target_folded: String,
}

/// 把使用记录对到当前索引。同一目标多次出现时保留较高次数和较近时间。
pub fn history_from_usage(
    records: &[AppRecord],
    marks: &[UsageMark],
) -> HashMap<AppId, HistoryScore> {
    let mut by_target: HashMap<&str, (u32, u64)> = HashMap::new();
    for mark in marks {
        if mark.target_folded.is_empty() || mark.launches == 0 {
            continue;
        }
        let slot = by_target
            .entry(mark.target_folded.as_str())
            .or_insert((0, 0));
        slot.0 = slot.0.max(mark.launches);
        slot.1 = slot.1.max(mark.last_launched_ms);
    }
    let mut history = HashMap::new();
    for record in records {
        let mut launches = 0u32;
        let mut last = 0u64;
        for key in usage_keys(record) {
            let Some((count, when)) = by_target.get(key.as_str()) else {
                continue;
            };
            launches = launches.max(*count);
            last = last.max(*when);
        }
        if launches == 0 {
            continue;
        }
        history.insert(
            record.id.clone(),
            HistoryScore {
                launches_30d: launches,
                last_launched_ms: last,
            },
        );
    }
    history
}

/// 比较用的路径：去掉 `\\?\`，反斜杠，小写。不访问磁盘。
pub fn fold_usage_path(file: &str) -> String {
    let stripped = if let Some(rest) = file.strip_prefix(r"\\?\") {
        if let Some(unc) = rest.strip_prefix(r"UNC\") {
            format!(r"\\{unc}")
        } else {
            rest.to_string()
        }
    } else {
        file.to_string()
    };
    stripped.replace('/', "\\").to_lowercase()
}

fn usage_keys(record: &AppRecord) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(aumid) = record.id.0.strip_prefix("pkg:") {
        keys.push(format!("pkg:{}", aumid.to_lowercase()));
    }
    let path = fold_usage_path(&record.launch_file);
    if !path.is_empty() && path != "explorer.exe" {
        keys.push(path);
    }
    keys
}

fn history_bonus(score: Option<&HistoryScore>, now_ms: u64) -> i64 {
    let Some(score) = score else {
        return 0;
    };
    let recency = if now_ms.saturating_sub(score.last_launched_ms) <= TEN_MINUTES_MS {
        80
    } else if now_ms.saturating_sub(score.last_launched_ms) <= ONE_DAY_MS {
        40
    } else {
        0
    };
    (i64::from(score.launches_30d) * 40 + recency).min(HISTORY_CAP)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(
        id: &str,
        title: &str,
        exe: &str,
        pinyin_full: &str,
        pinyin_initials: &str,
    ) -> AppRecord {
        AppRecord {
            id: AppId(id.to_string()),
            title: title.to_string(),
            subtitle: format!("{exe}.exe"),
            keys: MatchKeys {
                title_folded: fold_key(title),
                exe_folded: fold_key(exe),
                pinyin_full: pinyin_full.to_string(),
                pinyin_initials: pinyin_initials.to_string(),
            },
            launch_file: String::new(),
            launch_args: String::new(),
            launch_dir: String::new(),
            can_elevate: false,
        }
    }

    fn ids(hits: &[QueryHit]) -> Vec<&str> {
        hits.iter().map(|hit| hit.id.0.as_str()).collect()
    }

    fn sample(records: Vec<AppRecord>) -> Snapshot {
        Snapshot { records }
    }

    #[test]
    fn empty_query_returns_no_hits() {
        let snapshot = sample(vec![record("notepad", "记事本", "notepad", "", "")]);
        let history = HashMap::new();
        assert!(search(&snapshot, &history, "", 8, 0).is_empty());
        assert!(search(&snapshot, &history, "   ", 8, 0).is_empty());
    }

    #[test]
    fn folds_case_whitespace_and_trademark() {
        assert_eq!(fold_key("  Visual   Studio™ "), "visual studio");
    }

    #[test]
    fn chinese_title_gets_pinyin_keys() {
        let keys = keys_from_names("微信", "Weixin");
        assert_eq!(keys.title_folded, "微信");
        assert_eq!(keys.exe_folded, "weixin");
        assert_eq!(keys.pinyin_full, "weixin");
        assert_eq!(keys.pinyin_initials, "wx");
    }

    #[test]
    fn english_title_has_no_pinyin() {
        let keys = keys_from_names("Notepad", "notepad");
        assert!(keys.pinyin_full.is_empty());
        assert!(keys.pinyin_initials.is_empty());
    }

    #[test]
    fn matches_title_pinyin_and_initials() {
        let snapshot = sample(vec![
            record("notepad", "记事本", "notepad", "jishiben", "jsb"),
            record("wechat", "微信", "weixin", "weixin", "wx"),
            record("code", "Visual Studio Code", "code", "", ""),
        ]);
        let history = HashMap::new();
        assert_eq!(
            ids(&search(&snapshot, &history, "note", 8, 0)),
            vec!["notepad"]
        );
        assert_eq!(
            ids(&search(&snapshot, &history, "微信", 8, 0)),
            vec!["wechat"]
        );
        assert_eq!(
            ids(&search(&snapshot, &history, "weixin", 8, 0)),
            vec!["wechat"]
        );
        assert_eq!(
            ids(&search(&snapshot, &history, "wx", 8, 0)),
            vec!["wechat"]
        );
    }

    #[test]
    fn requires_every_token_on_the_same_field() {
        let snapshot = sample(vec![record("wechat", "微信", "weixin", "weixin", "wx")]);
        let history = HashMap::new();
        assert!(search(&snapshot, &history, "weixin notepad", 8, 0).is_empty());
    }

    #[test]
    fn executable_name_outranks_initials_when_text_matches_both() {
        let snapshot = sample(vec![
            record("initials", "微信", "weixin", "", "wx"),
            record("exe", "工具箱", "wx", "", ""),
        ]);
        let history = HashMap::new();
        assert_eq!(ids(&search(&snapshot, &history, "wx", 8, 0))[0], "exe");
    }

    #[test]
    fn exact_title_ranks_above_longer_fuzzy_title() {
        let snapshot = sample(vec![
            record("plus", "Notepad Plus", "notepadplus", "", ""),
            record("plain", "Notepad", "notepad", "", ""),
        ]);
        let history = HashMap::new();
        assert_eq!(
            ids(&search(&snapshot, &history, "notepad", 8, 0))[0],
            "plain"
        );
    }

    #[test]
    fn history_breaks_ties_but_does_not_override_a_much_better_match() {
        let snapshot = sample(vec![
            record("alpha", "Alpha", "tool", "", ""),
            record("beta", "Beta", "tool", "", ""),
            record("exact", "Tool", "other", "", ""),
        ]);
        let now = ONE_DAY_MS * 10;
        let mut history = HashMap::new();
        history.insert(
            AppId("beta".to_string()),
            HistoryScore {
                launches_30d: 3,
                last_launched_ms: now,
            },
        );
        let tied = search(&snapshot, &history, "tool", 8, now);
        let tool_ids: Vec<&str> = ids(&tied).into_iter().filter(|id| *id != "exact").collect();
        assert_eq!(tool_ids[0], "beta");

        history.insert(
            AppId("plus-history".to_string()),
            HistoryScore {
                launches_30d: 100,
                last_launched_ms: now,
            },
        );
        let snapshot = sample(vec![
            record("exact", "Notepad", "notepad", "", ""),
            record("plus-history", "Notepad Plus Extra", "unrelated", "", ""),
        ]);
        assert_eq!(
            ids(&search(&snapshot, &history, "notepad", 8, now))[0],
            "exact"
        );
    }

    #[test]
    fn frequent_app_ranks_above_an_alphabetical_tie() {
        let snapshot = sample(vec![
            record("blend", "Blend for Visual Studio", "blend", "", ""),
            record("vs", "Visual Studio", "devenv", "", ""),
            record("code", "Visual Studio Code", "code", "", ""),
        ]);
        let now = ONE_DAY_MS * 10;
        let mut history = HashMap::new();
        history.insert(
            AppId("code".to_string()),
            HistoryScore {
                launches_30d: 5,
                last_launched_ms: 0,
            },
        );
        history.insert(
            AppId("vs".to_string()),
            HistoryScore {
                launches_30d: 1,
                last_launched_ms: 0,
            },
        );
        assert_eq!(
            ids(&search(&snapshot, &history, "vis", 8, now)),
            vec!["code", "vs", "blend"]
        );
    }

    #[test]
    fn usage_marks_match_canonical_paths_and_package_ids() {
        let code = record("code", "Visual Studio Code", "code", "", "");
        let mut code = code;
        code.launch_file = r"\\?\C:\Apps\Code.exe".to_string();
        let notepad = record(
            "pkg:Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
            "Notepad",
            "",
            "",
            "",
        );
        let mut notepad = notepad;
        notepad.launch_file = "explorer.exe".to_string();
        let history = history_from_usage(
            &[code, notepad],
            &[
                UsageMark {
                    launches: 2,
                    last_launched_ms: 10,
                    target_folded: fold_usage_path(r"C:\Apps\Code.exe"),
                },
                UsageMark {
                    launches: 4,
                    last_launched_ms: 20,
                    target_folded: "pkg:microsoft.windowsnotepad_8wekyb3d8bbwe!app".to_string(),
                },
                UsageMark {
                    launches: 99,
                    last_launched_ms: 30,
                    target_folded: "explorer.exe".to_string(),
                },
            ],
        );
        assert_eq!(history[&AppId("code".to_string())].launches_30d, 2);
        assert_eq!(
            history[&AppId("pkg:Microsoft.WindowsNotepad_8wekyb3d8bbwe!App".to_string())]
                .launches_30d,
            4
        );
    }

    #[test]
    fn tie_on_score_orders_by_folded_title() {
        let snapshot = sample(vec![
            record("b", "Bravo", "same", "", ""),
            record("a", "Alpha", "same", "", ""),
        ]);
        let history = HashMap::new();
        assert_eq!(
            ids(&search(&snapshot, &history, "same", 8, 0)),
            vec!["a", "b"]
        );
    }

    #[test]
    fn respects_limit() {
        let snapshot = sample(vec![
            record("a", "Alpha", "tool", "", ""),
            record("b", "Beta", "tool", "", ""),
            record("c", "Gamma", "tool", "", ""),
        ]);
        assert_eq!(search(&snapshot, &HashMap::new(), "tool", 2, 0).len(), 2);
        assert!(search(&snapshot, &HashMap::new(), "tool", 0, 0).is_empty());
    }

    #[test]
    fn repeated_queries_reuse_matcher_without_changing_results() {
        let snapshot = sample(
            (0..2000)
                .map(|index| {
                    let name = format!("微信 Application {index:04}");
                    record(
                        &index.to_string(),
                        &name,
                        &format!("application{index}"),
                        "weixin",
                        "wx",
                    )
                })
                .collect(),
        );
        let history = HashMap::new();
        let mut session = SearchSession::default();
        let queries = [
            "app",
            "Application",
            "wx",
            "weixin",
            "微信",
            "0001",
            "",
            "nomatch",
        ];
        let mut timings = Vec::new();
        for query in queries.into_iter().cycle().take(80) {
            let started = std::time::Instant::now();
            let hits = session.search(&snapshot, &history, query, 8, 0);
            if !query.is_empty() {
                timings.push(started.elapsed());
            }
            assert_eq!(hits, search(&snapshot, &history, query, 8, 0));
            assert!(hits.len() <= 8);
        }
        timings.sort();
        let p95 = timings[timings.len() * 95 / 100];
        eprintln!(
            "2000 applications, reused search: p50={:?}, p95={p95:?}",
            timings[timings.len() / 2]
        );
        if !cfg!(debug_assertions) {
            assert!(
                p95 < std::time::Duration::from_millis(16),
                "release search must fit within one 16ms frame"
            );
        }
    }
}
