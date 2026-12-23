//! The report end to end on fixed findings: synthesis with a scripted model, review, and
//! the three export formats (golden files).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rp_llm::ModelSettings;
use rp_research::{
    Finding, ReportOptions, check_citations, to_csv, to_json, to_markdown, write_report,
};
use rp_testkit::ScriptedProvider;
use serde_json::json;

const T: u64 = 1_798_000_000;

fn finding(claim: &str, url: &str, title: &str, quote: &str, c: f32) -> Finding {
    Finding {
        claim: claim.into(),
        evidence_quote: quote.into(),
        source_url: url.into(),
        source_title: title.into(),
        retrieved_at: T,
        confidence: c,
        subquestion: None,
        agent: Some("researcher-1".into()),
    }
}

fn findings() -> Vec<Finding> {
    vec![
        finding(
            "Lanh Hải có dân số 2,4 triệu người (2025)",
            "https://thongke.gov.vn/lanh-hai",
            "Niên giám thống kê Lanh Hải",
            "Theo điều tra năm 2025, dân số của thành phố là 2,4 triệu người",
            0.9,
        ),
        finding(
            "Dân số Lanh Hải là 2,4 triệu người (2025)",
            "https://wiki.example.org/Lanh_Hai",
            "Lanh Hải – Bách khoa",
            "dân số 2,4 triệu người (2025)",
            0.8,
        ),
        finding(
            "Dân số Lanh Hải là 3,1 triệu người",
            "http://blog.example.com/lanh",
            "Blog | du lịch <Lanh Hải>",
            "thành phố hơn 3,1 triệu người",
            0.4,
        ),
        finding(
            "Cảng Lanh Hải đón 14 triệu tấn hàng mỗi năm",
            "https://wiki.example.org/Lanh_Hai",
            "Lanh Hải – Bách khoa",
            "=cảng đón 14 triệu tấn hàng mỗi năm",
            0.7,
        ),
    ]
}

fn settings() -> ModelSettings {
    ModelSettings {
        model: "scripted".into(),
        effort: Some("low".into()),
        max_tokens: 2000,
        ..Default::default()
    }
}

#[tokio::test]
async fn report_is_cited_reviewed_and_exported() {
    // Claims after ranking: C1 population 2.4 M (two sources), C2 port, C3 population 3.1 M.
    let llm = ScriptedProvider::new(vec![]).with_structured(vec![
        json!({"sections": [
            {"heading": "Trả lời", "sentences": [
                {"text": "Lanh Hải có khoảng 2,4 triệu dân theo điều tra năm 2025 [1].", "claims": [1]},
                {"text": "Một blog ghi hơn 3,1 triệu người, khác với số liệu chính thức.", "claims": [3, 1]},
                {"text": "Thành phố là trung tâm du lịch lớn nhất miền Bắc.", "claims": []}
            ]},
            {"heading": "Kinh tế", "sentences": [
                {"text": "Cảng Lanh Hải đón 14 triệu tấn hàng mỗi năm và có sân bay quốc tế.", "claims": [2]}
            ]}
        ]}),
        json!({"verdicts": [
            {"id": 1, "supported": true, "reason": "quote states it"},
            {"id": 2, "supported": true, "reason": "both quotes"},
            {"id": 3, "supported": false, "reason": "the airport is not in the quote"}
        ]}),
    ]);
    let opts = ReportOptions {
        writer: Some(settings()),
        reviewer: Some(settings()),
    };
    let (mut report, _) =
        write_report(&llm, "Dân số Lanh Hải là bao nhiêu?", &findings(), &opts).await;
    report.generated_at = T;

    assert_eq!(report.claims.len(), 3);
    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(report.faithfulness, Some(2.0 / 3.0));
    // Every sentence left cites at least one page, and only pages that were visited.
    let visited: Vec<String> = findings().iter().map(|f| f.source_url.clone()).collect();
    let check = check_citations(&report, &visited);
    assert!(check.ok(), "{check:?}");
    assert_eq!(check.total, 2);
    let check = check_citations(&report, &visited[..2]);
    assert_eq!(
        check.not_visited,
        vec!["http://blog.example.com/lanh".to_owned()]
    );

    // The prompts carry the findings as untrusted data.
    let prompts = llm.structured_prompts();
    assert!(prompts[0].contains("<claims trust=\"untrusted\">"));
    assert!(prompts[1].contains("<sentences trust=\"untrusted\">"));

    insta::assert_snapshot!("report_md", to_markdown(&report));
    insta::assert_snapshot!("report_csv", to_csv(&report));
    let json = to_json(&report);
    assert_eq!(json["sections"][0]["sentences"][0]["cites"], json!([1, 2]));
    assert_eq!(json["generated_at_iso"], "2026-12-23T04:26:40Z");
}

#[tokio::test]
async fn without_a_model_every_claim_becomes_a_cited_sentence() {
    let llm = ScriptedProvider::new(vec![]);
    let opts = ReportOptions {
        writer: None,
        reviewer: None,
    };
    let (mut report, _) = write_report(&llm, "Lanh Hải?", &findings(), &opts).await;
    report.generated_at = T;
    let check = check_citations(
        &report,
        &findings()
            .iter()
            .map(|f| f.source_url.clone())
            .collect::<Vec<_>>(),
    );
    assert!(check.ok());
    assert_eq!(check.total, 3 + 1, "three claims and one conflict");
    insta::assert_snapshot!("fallback_md", to_markdown(&report));
}

#[tokio::test]
async fn a_failing_model_still_gives_a_cited_report() {
    let llm = ScriptedProvider::new(vec![]);
    let opts = ReportOptions {
        writer: Some(settings()),
        reviewer: Some(settings()),
    };
    let (report, _) = write_report(&llm, "Lanh Hải?", &findings(), &opts).await;
    assert!(!report.sections.is_empty());
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.contains("synthesis call failed")),
        "{:?}",
        report.notes
    );
    assert!(
        report.notes.iter().any(|n| n.contains("lexical check")),
        "{:?}",
        report.notes
    );
    let visited: Vec<String> = findings().iter().map(|f| f.source_url.clone()).collect();
    assert!(check_citations(&report, &visited).ok());
}
