//! UI strings follow the Windows display language (two locales for now:
//! Simplified Chinese and English). Code comments and docs stay in English.

use std::sync::OnceLock;

use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    ZhCn,
    En,
}

/// Windows LANGID values for Chinese locales. Traditional variants currently
/// share the Simplified Chinese string table; splitting them is a local change.
fn is_chinese(langid: u16) -> bool {
    matches!(langid, 0x0804 | 0x0404 | 0x0C04 | 0x1004 | 0x1404)
}

pub fn system_lang() -> Lang {
    let langid = unsafe { GetUserDefaultUILanguage() } & 0xFFFF;
    if is_chinese(langid) { Lang::ZhCn } else { Lang::En }
}

#[derive(Debug, Clone, Copy)]
pub struct Strings {
    pub lang: Lang,
    pub settings: &'static str,
    pub exit: &'static str,
    pub topbar_pronounce: &'static str,
    pub topbar_favorite: &'static str,
    pub topbar_pin: &'static str,
    pub topbar_dict: &'static str,
    pub topbar_back: &'static str,
    pub topbar_forward: &'static str,
    pub search_hint: &'static str,
    pub no_entry: &'static str,
    pub no_dict: &'static str,
    pub no_suggestions: &'static str,
    pub history: &'static str,
    pub favorites: &'static str,
    pub dict_manager: &'static str,
    pub appearance: &'static str,
    pub about_diagnostics: &'static str,
    pub add_dict: &'static str,
    pub rebuild_index: &'static str,
}

const ZH_CN: Strings = Strings {
    lang: Lang::ZhCn,
    settings: "设置",
    exit: "退出",
    topbar_pronounce: "发音",
    topbar_favorite: "收藏",
    topbar_pin: "置顶",
    topbar_dict: "词典源",
    topbar_back: "后退",
    topbar_forward: "前进",
    search_hint: "输入要查询的词",
    no_entry: "未找到词条",
    no_dict: "没有启用的词典",
    no_suggestions: "没有联想结果",
    history: "历史",
    favorites: "收藏",
    dict_manager: "词库管理",
    appearance: "外观与缩放",
    about_diagnostics: "关于 / 诊断",
    add_dict: "添加词库",
    rebuild_index: "重建索引",
};

const EN: Strings = Strings {
    lang: Lang::En,
    settings: "Settings",
    exit: "Exit",
    topbar_pronounce: "Pronounce",
    topbar_favorite: "Favorite",
    topbar_pin: "Pin",
    topbar_dict: "Dictionary",
    topbar_back: "Back",
    topbar_forward: "Forward",
    search_hint: "Search a word",
    no_entry: "No entry found",
    no_dict: "No enabled dictionary",
    no_suggestions: "No suggestions",
    history: "History",
    favorites: "Favorites",
    dict_manager: "Dictionaries",
    appearance: "Appearance & zoom",
    about_diagnostics: "About / diagnostics",
    add_dict: "Add dictionary",
    rebuild_index: "Rebuild index",
};

static STRINGS: OnceLock<Strings> = OnceLock::new();

pub fn strings() -> &'static Strings {
    STRINGS.get_or_init(|| match system_lang() {
        Lang::ZhCn => ZH_CN,
        Lang::En => EN,
    })
}
