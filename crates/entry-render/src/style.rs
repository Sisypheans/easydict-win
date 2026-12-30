//! Base styles for the entry container, ported from `EntryRenderer.kt`.
//!
//! No `!important` font-size or body-background overrides: dictionary HTML
//! keeps its own typography. Dark colours follow `prefers-color-scheme` so
//! the system theme change needs no re-render.

pub const BASE_CSS: &str = r#"
html,body{margin:0;padding:0;background:#ffffff;}
body{padding:0 16px 30px;font-family:"Segoe UI","Noto Sans SC","Microsoft YaHei",sans-serif;
font-size:16px;line-height:1.65;color:#1D2634;word-wrap:break-word;overflow-wrap:break-word;
-webkit-tap-highlight-color:transparent;-webkit-user-select:text;user-select:text;}
::selection{background:#4C84F4;color:#ffffff;}
a{color:#3E70D8;text-decoration:none;}
h1{font-size:24px;font-weight:600;margin:0.2em 0;}
h2{font-size:21px;font-weight:600;margin:0.2em 0;}
h3{font-size:18px;font-weight:600;margin:0.2em 0;}
p{margin:0.5em 0;}
img{max-width:100%;height:auto;}
table{max-width:100%;border-collapse:collapse;}
td,th{padding:2px 6px;}
.edc-section{margin:0 0 4px;}
.edc-head{display:flex;align-items:center;justify-content:flex-start;
margin:10px -16px 10px;padding:12px 16px;background:#EEF4FB;
border-top:1px solid #E3ECF6;border-bottom:1px solid #DFE8F2;
font-size:14px;color:#3A4B63;cursor:pointer;user-select:none;-webkit-user-select:none;}
.edc-section:first-child .edc-head{margin-top:0;border-top:none;}
.edc-title{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;flex:0 1 auto;min-width:0;}
.edc-add{display:inline-flex;align-items:center;justify-content:center;flex:none;
width:22px;height:22px;margin:0 0 0 5px;border-radius:11px;
color:#3E70D8;border:1px solid #C9DAF5;background:#fff;}
.edc-add svg{width:15px;height:15px;display:block;fill:currentColor;}
.edc-chev{width:10px;height:10px;flex:none;margin:-5px 4px 0 auto;
border-right:2.2px solid #8C9BB0;border-bottom:2.2px solid #8C9BB0;
transform:rotate(45deg);transition:transform .2s ease,margin-top .2s ease;}
.edc-section.edc-collapsed .edc-chev{transform:rotate(-45deg);margin-top:0;}
.edc-section.edc-collapsed .edc-body{display:none;}
.edc-body{padding-top:10px;overflow:hidden;}
ul,ol{padding-left:1.25em;}
pre{white-space:pre-wrap;word-wrap:break-word;font-family:inherit;}
@media (prefers-color-scheme: dark){
  html,body{background:#10151D;color:#E7EDF6;}
  a{color:#6E9BFF;}
  .edc-head{background:#1A2332;border-color:#263449;color:#C4D0E2;}
  .edc-add{background:#141B26;border-color:#34486A;color:#8FAEFF;}
  .edc-chev{border-color:#7C8DA4;}
}
"#;

pub const TOGGLE_SCRIPT: &str =
    "function edcToggle(h){h.parentNode.classList.toggle('edc-collapsed');};\
     (function(){document.addEventListener('click',function(e){var n=e.target;while(n&&n!==document){if(n.tagName==='A'){var h=n.getAttribute('href')||'';if(h.indexOf('sound://')===0){e.preventDefault();if(window.easydict&&window.easydict.playSound){window.easydict.playSound(h.substring(8));}return;}}n=n.parentNode;}},true);})();";

/// CSS used while no dictionary is imported.
pub const EMPTY_STATE_CSS: &str = ".edc-empty{padding:28px 16px;color:#8A8F98;font-size:14px;}";
