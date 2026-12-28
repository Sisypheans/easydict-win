//! Base styles for the entry container, ported from `EntryRenderer.kt`.
//!
//! No `!important` font-size or body-background overrides: dictionary HTML
//! keeps its own typography. Dark colours follow `prefers-color-scheme` so
//! the system theme change needs no re-render.

pub const BASE_CSS: &str = r#"
html,body{margin:0;padding:0;background:#ffffff;}
body{padding:14px 16px 30px;font-family:"Segoe UI","Noto Sans SC","Microsoft YaHei",sans-serif;
font-size:16px;line-height:1.65;color:#111114;word-wrap:break-word;overflow-wrap:break-word;
-webkit-tap-highlight-color:transparent;}
a{color:#3478F6;text-decoration:none;}
h1{font-size:24px;font-weight:600;margin:0.2em 0;}
h2{font-size:21px;font-weight:600;margin:0.2em 0;}
h3{font-size:18px;font-weight:600;margin:0.2em 0;}
p{margin:0.5em 0;}
img{max-width:100%;height:auto;}
table{max-width:100%;border-collapse:collapse;}
td,th{padding:2px 6px;}
.edc-section{margin:0 0 4px;}
.edc-head{display:flex;align-items:center;justify-content:flex-start;
margin:10px -16px 10px;padding:12px 16px;background:#F2F4F8;
border-top:1px solid #E6E9EE;border-bottom:1px solid #E6E9EE;
font-size:14px;color:#4A5058;cursor:pointer;user-select:none;}
.edc-section:first-child .edc-head{margin-top:0;border-top:none;}
.edc-title{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;flex:0 1 auto;min-width:0;}
.edc-add{display:inline-block;flex:none;width:22px;height:22px;margin:0 0 0 5px;border-radius:11px;
line-height:21px;text-align:center;font-size:17px;color:#3478F6;
border:1px solid #B9CBE8;background:#fff;}
.edc-chev{width:10px;height:10px;flex:none;margin:-5px 4px 0 auto;
border-right:2.2px solid #7A828E;border-bottom:2.2px solid #7A828E;
transform:rotate(45deg);transition:transform .2s ease,margin-top .2s ease;}
.edc-section.edc-collapsed .edc-chev{transform:rotate(-45deg);margin-top:0;}
.edc-section.edc-collapsed .edc-body{display:none;}
.edc-body{padding-top:10px;overflow:hidden;}
ul,ol{padding-left:1.25em;}
pre{white-space:pre-wrap;word-wrap:break-word;font-family:inherit;}
@media (prefers-color-scheme: dark){
  html,body{background:#101114;color:#E7E8EA;}
  a{color:#6FA0FF;}
  .edc-head{background:#1B1D21;border-color:#26282D;color:#C6C9CE;}
  .edc-add{background:#101114;border-color:#3B4B66;color:#6FA0FF;}
  .edc-chev{border-color:#9AA0A9;}
}
"#;

pub const TOGGLE_SCRIPT: &str =
    "function edcToggle(h){h.parentNode.classList.toggle('edc-collapsed');}";

/// CSS used while no dictionary is imported.
pub const EMPTY_STATE_CSS: &str = ".edc-empty{padding:28px 16px;color:#8A8F98;font-size:14px;}";
