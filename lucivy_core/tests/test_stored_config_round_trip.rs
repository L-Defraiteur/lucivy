//! **Every field of `SchemaConfig` comes back from the stored config** (lucivy 4.6.1, 5 December 2026).
//!
//! `SchemaConfig::from_stored_json` keeps only the keys of an allowlist, so that a config written by another version
//! still opens. A field missing from that list is dropped at every reopen: `lazy_writer`, `writer_threads` and
//! `writer_heap` were (fixed on 2 December), and `dictionary_wait` still was (the index kept the setting in its
//! `meta.json`, the handle's config said nothing). The config below names **every** field, without
//! `..Default::default()`: a field added later breaks this test's build until it is listed here, and then this test
//! fails until the allowlist keeps it.

use lucivy_core::query::{FieldDef, SchemaConfig};

#[test]
fn every_field_of_the_schema_config_survives_the_stored_round_trip() {
    let config = SchemaConfig {
        fields: vec![FieldDef {
            name: "content".into(),
            field_type: "text".into(),
            stored: Some(true),
            indexed: Some(true),
            fast: Some(false),
        }],
        tokenizer: Some("default".into()),
        shards: Some(4),
        df_threshold: Some(1234),
        balance_weight: Some(0.3),
        sfx: Some(true),
        sfx_version: Some(4),
        shared_dictionary: Some(true),
        derived_in_ram: Some(false),
        positions: Some(false),
        dictionary_wait: Some(false),
        lazy_writer: Some(true),
        writer_threads: Some(2),
        writer_heap: Some(40_000_000),
        lookup_cache_min_slots: Some(1024),
        lookup_cache_max_slots: Some(65_536),
    };
    let stored = serde_json::to_vec(&config).unwrap();
    let back = SchemaConfig::from_stored_json(&stored).unwrap();
    let (a, b) = (serde_json::to_value(&config).unwrap(), serde_json::to_value(&back).unwrap());
    for (key, value) in a.as_object().unwrap() {
        assert_eq!(b.get(key), Some(value), "`{key}` does not come back from the stored config");
    }
    assert_eq!(a, b);
}
