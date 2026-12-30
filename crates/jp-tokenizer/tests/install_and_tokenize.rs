//! Manual check: download a real V1 dictionary via the local proxy and
//! tokenise a sentence. Run with:
//! cargo test -p jp-tokenizer --test install_and_tokenize -- --ignored --nocapture

use std::path::PathBuf;

use jp_tokenizer::{DictType, JpTokenizer, Source, install, installed, latest_version};

fn root() -> PathBuf {
    if let Ok(p) = std::env::var("EASYDICT_SUDACHI_ROOT") { return PathBuf::from(p); }
    // <target>/debug/deps/<test>.exe -> <target>/debug/sudachi
    std::env::current_exe().unwrap()
        .parent().and_then(|p| p.parent()).unwrap().to_path_buf()
        .join("sudachi")
}

#[test]
#[ignore]
fn install_and_tokenize() {
    let root = root();
    let proxy = Some("http://127.0.0.1:7893");
    if installed(&root).is_none() {
        let version = latest_version(Source::Official, proxy).expect("latest version");
        println!("latest V1 version: {version}");
        let path = install(&root, DictType::Small, &version, Source::Official, proxy)
            .expect("install dictionary");
        println!("installed {}", path.display());
    }
    let dic = installed(&root).expect("dictionary installed");
    let tok = JpTokenizer::open(&dic).expect("open tokenizer");
    let ms = tok.tokenize("日本語を勉強します").expect("tokenize");
    for m in &ms {
        println!("{} | {} | {} | {:?}", m.surface, m.dictionary_form, m.normalized_form, m.pos);
    }
    assert!(!ms.is_empty());
    assert!(tok.lookup_candidates("勉強します").contains(&"勉強".to_string()));
}
