//! Banc : la durée d'un commit, d'un rebâti entier et d'une maintenance (purge puis compaction) sur un index de la forme
//! d'un index de code (4 éclats, `sfx_version` 4, sans positions, champs texte `content`/`docstring`/`name` et chaînes
//! `_org`/`_project`), bâti de documents INVENTÉS (syllabes tirées au hasard, graine fixe) ; et l'attente d'une recherche
//! lancée pendant chaque maintenance. Voir README.md à côté.
use lucivy_core::maintenance::MaintenanceRequest;
use lucivy_core::query::{QueryConfig, SchemaConfig};
use lucivy_core::sharded_handle::ShardedHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

struct Gen(u64);
impl Gen {
    fn next(&mut self) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 }
    fn mot(&mut self) -> String {
        const SYL: [&str; 24] = ["ka", "lo", "mi", "tru", "vex", "pan", "dor", "sil", "gra", "nu", "fe", "zor", "bel", "qua", "rin", "tos", "ul", "wy", "cha", "ep", "jo", "har", "mek", "is"];
        let n = 2 + (self.next() % 3) as usize; (0..n).map(|_| SYL[(self.next() % 24) as usize]).collect()
    }
    fn texte(&mut self, mots: usize) -> String {
        let mut s = String::new();
        for i in 0..mots {
            let m = self.mot();
            match self.next() % 9 { 0 => s.push_str(&format!("{m}_{}", self.mot())), 1 => s.push_str(&format!("{m}({});", self.mot())), 2 => s.push_str(&m.to_uppercase()), _ => s.push_str(&m) }
            s.push(if i % 12 == 11 { '\n' } else { ' ' });
        }
        s
    }
}

fn doc(g: &mut Gen) -> serde_json::Value {
    let mots = 40 + (g.next() % 400) as usize;
    let content = g.texte(mots); let nd = 8 + (g.next() % 20) as usize; let docstring = g.texte(nd); let name = g.mot();
    serde_json::json!({ "content": content, "docstring": docstring, "name": name, "_org": "org-fictive", "_project": "projet-fictif" })
}

fn config() -> SchemaConfig {
    serde_json::from_value(serde_json::json!({
        "fields": [ {"name":"content","type":"text","stored":true}, {"name":"docstring","type":"text","stored":true},
                    {"name":"name","type":"text","stored":true}, {"name":"_org","type":"string","stored":true}, {"name":"_project","type":"string","stored":true} ],
        "shards": 4, "sfx_version": 4, "positions": false })).unwrap()
}

fn mediane(v: &[f64]) -> (f64, f64) { let mut s = v.to_vec(); s.sort_by(|a, b| a.partial_cmp(b).unwrap()); let n = s.len(); (if n % 2 == 0 { (s[n / 2 - 1] + s[n / 2]) / 2.0 } else { s[n / 2] }, s[n - 1]) }
fn brut(v: &[f64]) -> String { v.iter().map(|x| format!("{x:.0}")).collect::<Vec<_>>().join(" ") }

/// Bâtit `base` documents par lots de 2 000, un commit par lot ; rend la durée totale et celle de chaque commit (ms).
fn batir(dir: &str, base: u64) -> (ShardedHandle, f64, Vec<f64>) {
    let _ = std::fs::remove_dir_all(dir);
    let h = ShardedHandle::create(dir, &config()).unwrap();
    let mut g = Gen(0x5eed_1234_abcd); let t = Instant::now(); let mut n = 0u64; let mut lots = Vec::new();
    while n < base {
        for _ in 0..2000 { if n >= base { break; } h.add_document_json(n, &doc(&mut g)).unwrap(); n += 1; }
        let c = Instant::now(); h.commit().unwrap(); lots.push(c.elapsed().as_secs_f64() * 1e3);
    }
    (h, t.elapsed().as_secs_f64(), lots)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = a.get(1).expect("usage : banc_commit_fusion <dossier> [documents=70000] [rebâtis=3]").clone();
    let base: u64 = a.get(2).map(|v| v.parse().unwrap()).unwrap_or(70_000);
    let rebatis: usize = a.get(3).map(|v| v.parse().unwrap()).unwrap_or(3);
    let (h, s, _) = batir(&dir, base);
    println!("BASE {base} documents par lots de 2 000 en {s:.1} s ; taille {} octets", h.index_bytes());
    let mut g = Gen(0xdead_beef_0042); let mut id = base;
    for &n in &[1usize, 200, 2000] {
        let mut v = Vec::new();
        for _ in 0..10 {
            for _ in 0..n { h.add_document_json(id, &doc(&mut g)).unwrap(); id += 1; }
            let c = Instant::now(); h.commit().unwrap(); v.push(c.elapsed().as_secs_f64() * 1e3);
        }
        let (m, p) = mediane(&v);
        println!("COMMIT de {n} documents ajoutés : médiane {m:.0} ms, pire {p:.0} ms ; brut (ms) : {}", brut(&v));
    }
    let mut r = Vec::new();
    for k in 0..rebatis {
        let d2 = format!("{dir}-rebati-{k}");
        let (h2, s2, lots) = batir(&d2, base); drop(h2); let _ = std::fs::remove_dir_all(&d2);
        let (m, p) = mediane(&lots);
        println!("REBATI {} : {base} documents en {s2:.1} s ; commit de lot médian {m:.0} ms, pire {p:.0} ms ({} lots)", k + 1, lots.len());
        r.push(s2);
    }
    if !r.is_empty() { let (m, p) = mediane(&r); println!("REBATIS : médiane {m:.1} s, pire {p:.1} s ; brut (s) : {}", r.iter().map(|x| format!("{x:.1}")).collect::<Vec<_>>().join(" ")); }
    let q: QueryConfig = serde_json::from_value(serde_json::json!({"type":"contains","field":"content","value":"kalo"})).unwrap();
    let c = Instant::now(); let _ = h.search(&q, 10, None); println!("RECHERCHE au repos : {:.0} ms", c.elapsed().as_secs_f64() * 1e3);
    let mut vivants: Vec<u64> = (0..id).collect(); let mut d = Vec::new();
    for passe in 0..3 {
        let (purge, garde): (Vec<u64>, Vec<u64>) = vivants.iter().enumerate().fold((Vec::new(), Vec::new()), |(mut p, mut g), (i, n)| { if i % 10 == 0 { p.push(*n) } else { g.push(*n) } (p, g) });
        let req = MaintenanceRequest { purge_node_ids: purge, compact: true, ..Default::default() };
        let fini = AtomicBool::new(false);
        let (rapport, ms, lat) = std::thread::scope(|s| {
            let ch = s.spawn(|| { let mut v = Vec::new(); while !fini.load(Ordering::Relaxed) {
                let c = Instant::now(); let _ = h.search(&q, 10, None); v.push(c.elapsed().as_secs_f64() * 1e3);
                std::thread::sleep(std::time::Duration::from_millis(100)); } v });
            let c = Instant::now(); let r = h.maintain(&req); let ms = c.elapsed().as_secs_f64() * 1e3;
            fini.store(true, Ordering::Relaxed); (r, ms, ch.join().unwrap())
        });
        let rp = rapport.expect("maintain"); let (lm, lp) = if lat.is_empty() { (0.0, 0.0) } else { mediane(&lat) };
        println!("MAINTENANCE {} : {} purgés sur {} vivants, compaction comprise : {ms:.0} ms (purge {} ms, compaction {} ms, {} tours de fusion) ; recherches pendant ce temps : {}, médiane {lm:.0} ms, pire {lp:.0} ms ; brut (ms) : {}",
                 passe + 1, rp.purged, vivants.len(), rp.purge_ms, rp.compact_ms, rp.merge_rounds, lat.len(), brut(&lat));
        d.push(ms); vivants = garde;
    }
    let (m, p) = mediane(&d); println!("MAINTENANCES : médiane {m:.0} ms, pire {p:.0} ms ; brut (ms) : {}", brut(&d));
    drop(h); let _ = std::fs::remove_dir_all(&dir);
}
