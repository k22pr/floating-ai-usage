//! UI text in Korean, English, Japanese and Chinese. Language lives on the UI thread only.
use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Lang { Ko, En, Ja, Zh }

pub const ALL: [Lang; 4] = [Lang::Ko, Lang::En, Lang::Ja, Lang::Zh];

impl Lang {
    pub fn code(self) -> &'static str {
        ["ko", "en", "ja", "zh"][self as usize]
    }
    pub fn from_code(c: &str) -> Option<Lang> {
        ALL.into_iter().find(|l| l.code() == c)
    }
    /// Name in its own language, for the menu.
    pub fn native(self) -> &'static str {
        ["한국어", "English", "日本語", "中文"][self as usize]
    }
    /// DirectWrite locale, so CJK fallback picks that language's glyphs.
    pub fn locale(self) -> &'static str {
        ["ko-KR", "en-US", "ja-JP", "zh-CN"][self as usize]
    }
    /// From a Windows LANGID (primary language in the low 10 bits); anything unknown is English.
    pub fn from_langid(id: u16) -> Lang {
        match id & 0x3ff { 0x12 => Lang::Ko, 0x11 => Lang::Ja, 0x04 => Lang::Zh, _ => Lang::En }
    }
    pub fn system() -> Lang {
        Lang::from_langid(unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() })
    }
}

thread_local!(static LANG: Cell<Lang> = const { Cell::new(Lang::Ko) });

pub fn set(l: Lang) {
    LANG.with(|c| c.set(l));
}
pub fn get() -> Lang {
    LANG.with(Cell::get)
}

#[derive(Clone, Copy)]
pub enum T {
    NotStarted, Resetting, Hours5, Weekly, OtherModels,
    TokenExpiredLong, TokenExpired, LoginNeeded, ReadFailedLong, ReadFailed,
    JustNow, MinAgo, HoursAgo, Updated, Stale, Loading, Memory, Network, NotInstalled, NoAgents, NothingShown, UsedSuffix, AppName,
    MenuShow, Refresh, ToLine, ToList, Lock, Autostart, ToRemaining, ToUsed, HideCapture, OpenSettings, Language,
    Day, Hour, Min, UnitGap, Taskbar, TaskbarLeft, AutoUpdate, LowestOnly, CheckUpdate, UpToDate, UpdateFailed, AppMissing, Quit,
}

const N: usize = T::Quit as usize + 1;

#[rustfmt::skip]
static TEXT: [[&str; N]; 4] = [
    ["시작 전", "갱신 중", "5시간", "주간", "외부 모델",
     "토큰이 만료됐어요. claude를 한 번 실행해 주세요.", "토큰 만료", "로그인 필요", "사용량을 읽지 못했어요", "읽기 실패",
     "방금", "{}분 전", "{}시간 전", "{} 갱신", "{} 값", "불러오는 중", "메모리", "네트워크", "설치 안 됨", "설치된 에이전트가 없어요",
     "표시할 항목이 없어요. 오른쪽 클릭으로 켜세요", " 사용", "AI 사용량",
     "표시 항목", "새로고침", "한 줄로 보기", "목록으로 보기", "잠금\tCtrl+Alt+U", "부팅 시 자동 실행",
     "남은 양으로 보기", "사용량으로 보기", "화면 공유에서 숨기기", "설정 파일 열기", "언어",
     "일", "시간", "분", " ", "작업 표시줄에 넣기", "작업 표시줄 왼쪽에 두기", "자동 업데이트", "적게 남은 한도만 보기", "업데이트 확인", "최신 버전이에요", "업데이트를 확인하지 못했어요", "{} 앱을 열지 못했어요", "종료"],
    ["Not used", "Resetting", "5h", "Weekly", "Other",
     "Token expired. Run claude once.", "Token expired", "Sign in needed", "Couldn't read usage", "Read failed",
     "just now", "{}m ago", "{}h ago", "Updated {}", "from {}", "Loading", "Memory", "Network", "not installed", "No agents installed",
     "Nothing to show. Right-click to turn items on", " used", "AI usage",
     "Show", "Refresh", "One-line view", "List view", "Lock\tCtrl+Alt+U", "Start with Windows",
     "Show remaining", "Show used", "Hide from screen sharing", "Open settings file", "Language",
     "d", "h", "m", " ", "Show in taskbar", "Put it at the taskbar's left end", "Auto-update", "Only the tightest limit", "Check for updates", "You have the latest version", "Couldn't check for updates", "Couldn't open the {} app", "Quit"],
    ["未開始", "リセット中", "5時間", "週間", "外部モデル",
     "トークンの期限が切れました。claude を一度実行してください。", "期限切れ", "ログインが必要", "使用量を取得できません", "取得失敗",
     "たった今", "{}分前", "{}時間前", "{}更新", "{}の値", "読み込み中", "メモリ", "ネットワーク", "未インストール", "エージェントがインストールされていません",
     "表示する項目がありません。右クリックでオンにしてください", " 使用", "AI 使用量",
     "表示項目", "更新", "1行表示", "リスト表示", "ロック\tCtrl+Alt+U", "Windows 起動時に実行",
     "残量で表示", "使用量で表示", "画面共有で非表示", "設定ファイルを開く", "言語",
     "日", "時間", "分", "", "タスクバーに表示", "タスクバーの左端に置く", "自動更新", "残りが少ない枠だけ表示", "アップデートを確認", "最新バージョンです", "アップデートを確認できませんでした", "{} アプリを開けませんでした", "終了"],
    ["未开始", "重置中", "5小时", "每周", "外部模型",
     "令牌已过期，请运行一次 claude。", "令牌过期", "需要登录", "无法读取用量", "读取失败",
     "刚刚", "{}分钟前", "{}小时前", "{}更新", "{}的数据", "加载中", "内存", "网络", "未安装", "未安装任何代理",
     "没有可显示的项目。右键单击以开启", " 已用", "AI 用量",
     "显示项目", "刷新", "单行视图", "列表视图", "锁定\tCtrl+Alt+U", "开机自动启动",
     "显示剩余", "显示已用", "在屏幕共享中隐藏", "打开设置文件", "语言",
     "天", "小时", "分", "", "在任务栏中显示", "放在任务栏左端", "自动更新", "仅显示剩余较少的额度", "检查更新", "已是最新版本", "无法检查更新", "无法打开 {} 应用", "退出"],
];

pub fn t(k: T) -> &'static str {
    TEXT[get() as usize][k as usize]
}

/// `t(k)` with its `{}` replaced.
pub fn tf(k: T, arg: impl std::fmt::Display) -> String {
    t(k).replacen("{}", &arg.to_string(), 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn codes_round_trip() {
        for l in ALL { assert_eq!(Lang::from_code(l.code()), Some(l)); }
        assert_eq!(Lang::from_code("fr"), None);
    }
    #[test] fn langid_maps() {
        assert_eq!(Lang::from_langid(0x0412), Lang::Ko);
        assert_eq!(Lang::from_langid(0x0411), Lang::Ja);
        assert_eq!(Lang::from_langid(0x0804), Lang::Zh); // zh-CN
        assert_eq!(Lang::from_langid(0x0404), Lang::Zh); // zh-TW
        assert_eq!(Lang::from_langid(0x0409), Lang::En);
        assert_eq!(Lang::from_langid(0x040c), Lang::En); // French → English
    }
    #[test] fn templates_have_one_slot() {
        for l in ALL {
            set(l);
            for k in [T::MinAgo, T::HoursAgo, T::Updated, T::Stale] { assert_eq!(t(k).matches("{}").count(), 1); }
        }
        set(Lang::En);
        assert_eq!(tf(T::Updated, tf(T::MinAgo, 5)), "Updated 5m ago");
    }
}
