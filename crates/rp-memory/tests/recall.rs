//! Semantic recall on a small labelled set, and the timing targets of Phase 5.
//!
//! The set mixes Vietnamese and English and asks questions in other words than the stored
//! texts, while sharing the key terms (names, numbers, topics) that a research question shares
//! with its earlier findings.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use rp_memory::{Doc, Embedder, FlatIndex, HashEmbedder, SemanticStore, VectorIndex};

const CORPUS: &[(&str, &str)] = &[
    (
        "lanh-pop",
        "Thành phố Lanh Hải có dân số 2,4 triệu người theo điều tra năm 2025.",
    ),
    (
        "lanh-area",
        "Diện tích của Lanh Hải là 1.180 km², phần lớn là đồng bằng ven biển.",
    ),
    (
        "lanh-port",
        "Cảng Lanh Hải đón 14 triệu tấn hàng mỗi năm, đứng thứ ba cả nước.",
    ),
    (
        "lanh-mayor",
        "Chủ tịch thành phố Lanh Hải hiện nay là bà Trần Mai Phương, nhậm chức năm 2023.",
    ),
    (
        "kova-founded",
        "Kova Robotics was founded in 2014 in Tallinn by Mart Kask and Liis Saar.",
    ),
    (
        "kova-revenue",
        "Kova Robotics reported revenue of 84 million euros for fiscal year 2025.",
    ),
    (
        "kova-staff",
        "Kova Robotics employs about 620 people across three offices.",
    ),
    (
        "kova-product",
        "The flagship Kova K7 delivery robot carries up to 40 kg at 6 km/h.",
    ),
    (
        "river-length",
        "The Sarn river is 612 kilometres long and flows into the Grey Sea.",
    ),
    (
        "river-dam",
        "The Upper Sarn dam produces 1.4 GW of hydroelectric power.",
    ),
    (
        "tea-price",
        "Giá chè Mộc Sơn loại một tăng lên 320.000 đồng một kg trong tháng 10.",
    ),
    (
        "tea-export",
        "Mộc Sơn xuất khẩu 9.000 tấn chè sang Nhật Bản và Đài Loan năm ngoái.",
    ),
    (
        "tea-area",
        "Vùng chè Mộc Sơn rộng 5.600 ha, trồng chủ yếu giống chè shan tuyết.",
    ),
    (
        "vaccine-trial",
        "The Phase III trial of the NR-9 vaccine enrolled 31,000 volunteers in 12 countries.",
    ),
    (
        "vaccine-efficacy",
        "NR-9 showed 87 percent efficacy against severe illness after two doses.",
    ),
    (
        "vaccine-storage",
        "NR-9 vaccine can be stored in an ordinary refrigerator for six months.",
    ),
    (
        "bridge-open",
        "Cầu Tân Vĩnh khánh thành ngày 2 tháng 9 năm 2024 sau bốn năm thi công.",
    ),
    (
        "bridge-length",
        "Cầu Tân Vĩnh dài 3,2 km với nhịp chính dây văng 450 m.",
    ),
    (
        "bridge-cost",
        "Tổng vốn đầu tư cầu Tân Vĩnh là 7.800 tỷ đồng.",
    ),
    (
        "lang-speakers",
        "About 1.3 million people speak Oskan as their first language.",
    ),
    (
        "lang-script",
        "Oskan is written in a Latin alphabet of 29 letters since the 1931 reform.",
    ),
    (
        "rail-speed",
        "The Northern Line express trains reach 250 km/h between Ardo and Velle.",
    ),
    (
        "rail-ticket",
        "A second-class ticket from Ardo to Velle on the Northern Line costs 46 euros.",
    ),
    (
        "rail-time",
        "The journey from Ardo to Velle takes 2 hours 10 minutes on the express.",
    ),
    (
        "coffee-yield",
        "Năng suất cà phê Đắk Lam đạt 3,1 tấn nhân mỗi ha trong vụ 2025.",
    ),
    (
        "coffee-price",
        "Giá cà phê nhân xô tại Đắk Lam đạt 118.000 đồng mỗi kg.",
    ),
    (
        "solar-capacity",
        "The Brava solar park has a capacity of 900 MW on 1,700 hectares.",
    ),
    (
        "solar-panels",
        "Brava solar park uses 1.6 million bifacial panels.",
    ),
    (
        "museum-visitors",
        "Bảo tàng Hoà Lạc đón 860.000 lượt khách năm 2025.",
    ),
    (
        "museum-ticket",
        "Vé vào Bảo tàng Hoà Lạc giá 40.000 đồng, miễn phí cho trẻ em dưới 6 tuổi.",
    ),
];

/// Each query with the one text it should find.
const QUERIES: &[(&str, &str)] = &[
    ("Lanh Hải có bao nhiêu dân?", "lanh-pop"),
    ("How large is Lanh Hai in square kilometres?", "lanh-area"),
    ("Who is the mayor (chủ tịch) of Lanh Hải?", "lanh-mayor"),
    ("cargo volume of the Lanh Hai port per year", "lanh-port"),
    ("When and where was Kova Robotics founded?", "kova-founded"),
    ("Kova Robotics annual revenue 2025", "kova-revenue"),
    ("how many employees does Kova have", "kova-staff"),
    ("payload of the Kova K7 robot", "kova-product"),
    ("length of the Sarn river", "river-length"),
    ("giá chè Mộc Sơn hiện nay", "tea-price"),
    ("Mộc Sơn exports tea to which countries?", "tea-export"),
    (
        "NR-9 vaccine efficacy against severe illness",
        "vaccine-efficacy",
    ),
    ("how many volunteers in the NR-9 trial", "vaccine-trial"),
    ("cầu Tân Vĩnh khánh thành khi nào", "bridge-open"),
    ("chi phí xây cầu Tân Vĩnh", "bridge-cost"),
    (
        "How many letters does the Oskan alphabet have?",
        "lang-script",
    ),
    ("ticket price Ardo to Velle Northern Line", "rail-ticket"),
    ("năng suất cà phê Đắk Lam", "coffee-yield"),
    ("capacity of Brava solar park in MW", "solar-capacity"),
    ("giá vé bảo tàng Hoà Lạc", "museum-ticket"),
];

fn recall_at(store: &SemanticStore, k: usize) -> f64 {
    let found = QUERIES
        .iter()
        .filter(|(q, want)| {
            let hits = store.search(q, k, |_| true).unwrap();
            let ok = hits.iter().any(|h| h.doc.id == *want);
            if !ok {
                let got: Vec<&str> = hits.iter().map(|h| h.doc.id.as_str()).collect();
                eprintln!("missed {want:?} for {q:?}: {got:?}");
            }
            ok
        })
        .count();
    found as f64 / QUERIES.len() as f64
}

fn corpus_store(embedder: Arc<dyn Embedder>) -> SemanticStore {
    let mut store = SemanticStore::in_memory(embedder);
    store
        .add(
            CORPUS
                .iter()
                .map(|(id, text)| Doc::new(*id, *text))
                .collect(),
        )
        .unwrap();
    store
}

#[test]
fn hash_embedder_recall_at_5_is_at_least_0_8() {
    let store = corpus_store(Arc::new(HashEmbedder::default()));
    let r5 = recall_at(&store, 5);
    let r1 = recall_at(&store, 1);
    eprintln!("hash embedder: recall@1 {r1:.2}, recall@5 {r5:.2}");
    assert!(r5 >= 0.8, "recall@5 {r5}");
}

#[cfg(feature = "fastembed")]
#[test]
#[ignore = "downloads the multilingual-e5-small model (~120 MB)"]
fn fastembed_recall_and_speed() {
    let dir = std::env::var("RP_MODEL_CACHE").unwrap_or_else(|_| ".fastembed_cache".into());
    let model = Arc::new(rp_memory::embed::FastEmbedder::multilingual_small(dir.into()).unwrap());
    let store = corpus_store(model.clone());
    let r5 = recall_at(&store, 5);
    eprintln!("fastembed: recall@5 {r5:.2}");
    assert!(r5 >= 0.8, "recall@5 {r5}");

    let chunks = chunks(1000);
    let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
    let started = Instant::now();
    model.embed_passages(&refs).unwrap();
    let took = started.elapsed();
    eprintln!("fastembed: 1000 chunks in {took:?}");
    assert!(took < Duration::from_secs(30), "{took:?}");
}

/// About 1000 characters each, like the chunks research cuts pages into.
fn chunks(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            let (_, text) = CORPUS[i % CORPUS.len()];
            format!("Đoạn {i}. {}", text.repeat(1000 / text.len() + 1))
        })
        .collect()
}

#[test]
fn hash_embedder_embeds_1000_chunks_well_under_30_seconds() {
    let chunks = chunks(1000);
    let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
    let started = Instant::now();
    let out = HashEmbedder::default().embed_passages(&refs).unwrap();
    let took = started.elapsed();
    eprintln!("hash embedder: 1000 chunks in {took:?}");
    assert_eq!(out.len(), 1000);
    assert!(took < Duration::from_secs(30), "{took:?}");
}

/// A small deterministic generator, so the test needs no `rand`.
fn unit_vectors(n: usize, dim: usize, mut seed: u64) -> Vec<Vec<f32>> {
    (0..n)
        .map(|_| {
            let mut v: Vec<f32> = (0..dim)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed % 2001) as f32 / 1000.0 - 1.0
                })
                .collect();
            rp_memory::embed::normalize(&mut v);
            v
        })
        .collect()
}

#[test]
#[ignore = "timing target for a release build: cargo nextest run --release -p rp-memory --run-ignored only"]
fn top_10_over_100k_vectors_p95_under_20ms() {
    if cfg!(debug_assertions) {
        eprintln!("skipped: the target is for a release build (--release)");
        return;
    }
    let dim = 384;
    let mut idx = FlatIndex::new(dim);
    for v in unit_vectors(100_000, dim, 0x9e37_79b9_7f4a_7c15) {
        idx.push(&v).unwrap();
    }
    let queries = unit_vectors(100, dim, 42);
    let mut times: Vec<Duration> = queries
        .iter()
        .map(|q| {
            let started = Instant::now();
            let hits = idx.search(q, 10, &|_| true);
            let took = started.elapsed();
            assert_eq!(hits.len(), 10);
            took
        })
        .collect();
    times.sort();
    let p50 = times[times.len() / 2];
    let p95 = times[times.len() * 95 / 100];
    eprintln!("top-10 over 100k x {dim}: p50 {p50:?}, p95 {p95:?}");
    assert!(p95 < Duration::from_millis(20), "p95 {p95:?}");
}
