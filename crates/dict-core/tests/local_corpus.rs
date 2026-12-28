//! Manual integration check against real user dictionaries.
//! Run with: cargo test -p dict-core --test local_corpus -- --ignored --nocapture

use std::path::PathBuf;

use dict_core::{DictSource, open_docs};
use storage::Db;

#[test]
#[ignore]
fn lookup_real_dictionaries() {
    let root = PathBuf::from(
        std::env::var("EASYDICT_TEST_DICT").unwrap_or_else(|_| "F:/Tools/GoldenDict/content".into()),
    );
    if !root.is_dir() { eprintln!("no test dictionary dir"); return; }
    let dbp = std::env::temp_dir().join(format!("ed-dict-test-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&dbp);
    let db = Db::open(&dbp).unwrap();
    let added = db.import(&root).unwrap();
    println!("imported {added} documents");
    let set = open_docs(&db.list().unwrap()).unwrap();
    println!("opened {} dictionaries: {:?}", set.len(), set.titles());
    assert!(!set.is_empty());
    for term in ["hello", "test", "the", "苹果", "日本語"] {
        let hits = set.lookup(term).unwrap();
        println!("{term}: {} hits", hits.len());
        for h in hits.iter().take(2) {
            println!("   dict={} key={} html_len={}", h.dict_id, h.key, h.html.len());
        }
    }
    println!("prefix 'hel': {:?}", set.prefix("hel", 10).unwrap());
    let mdd = root.join("longman/朗文当代高级英语词典6th.mdd");
    if mdd.is_file() {
        let f = mdictlib::MddFile::open(&mdd).unwrap();
        if let Some(Ok(k)) = f.keys().next() {
            let bytes = set.resource(k.key()).unwrap();
            println!("mdd key {} -> {} bytes", k.key(), bytes.as_ref().map(|b| b.len()).unwrap_or(0));
            assert!(bytes.is_some(), "MDD resource must resolve through the set");
        }
    }
    let _ = std::fs::remove_file(&dbp);
}
