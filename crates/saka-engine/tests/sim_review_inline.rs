#![allow(clippy::unwrap_used, reason = "tests fail loudly on a broken setup")]

use std::fmt::Write as _;

use saka_core::review::{Finding, MAX_INLINE_COMMENTS};
use saka_core::secret::SecretText;
use saka_core::vocab::{ReviewEvent, ReviewOutcome, Severity, Stage, StagePhase};
use saka_ports::{ChangeDiff, Scm, ScmCapabilities};
use saka_testkit::{
    ChangeSpec, FAKE_CAPABILITIES, FAKE_INTEGRATION, Layout, ReviewReply, SHOP_REPO, Sim,
    SimConfig, repo_entry, saka_toml,
};

const STEPS: usize = 12_000;

const REVIEW_ONLY: &str = "[workflow]\npreset = \"custom\"\n\n[workflow.change_request]\n\n[workflow.stages]\nreview = \"auto\"\n";

fn layout() -> Layout {
    let mut text = saka_toml("shop", &[repo_entry("shop", SHOP_REPO, "")]);
    text.push('\n');
    text.push_str(REVIEW_ONLY);
    Layout {
        saka_toml: text,
        ..Layout::default()
    }
}

fn sim() -> Sim {
    Sim::multi_repo(SimConfig::default(), &layout())
}

fn reviewed(sim: &Sim) -> bool {
    sim.externals()
        .iter()
        .any(|t| t.is_at(Stage::Review, StagePhase::Reviewed))
}

fn open_with_diff(sim: &Sim, branch: &str, diff_text: &str) -> u64 {
    let number = sim
        .world
        .open_external_change(SHOP_REPO, ChangeSpec::new("Add retries", "alice", branch));
    let head = sim
        .block_on(sim.world.branch_head(FAKE_INTEGRATION, SHOP_REPO, branch))
        .unwrap()
        .unwrap();
    sim.world.script_change_diff(
        &head,
        ChangeDiff {
            text: diff_text.to_string(),
            files: vec!["src/lib.rs".into()],
            truncated: false,
            omitted_files: 0,
        },
    );
    number
}

fn mixed_findings() -> Vec<Finding> {
    vec![
        Finding {
            path: Some("src/lib.rs".into()),
            line: Some(12),
            severity: Severity::Major,
            body: "added-line-bug".into(),
        },
        Finding {
            path: Some("src/lib.rs".into()),
            line: Some(10),
            severity: Severity::Blocker,
            body: "context-line-bug".into(),
        },
        Finding {
            path: Some("src/lib.rs".into()),
            line: Some(99),
            severity: Severity::Minor,
            body: "outside-hunk-note".into(),
        },
        Finding {
            path: Some("src/other.rs".into()),
            line: None,
            severity: Severity::Nit,
            body: "file-level-note".into(),
        },
    ]
}

const SAMPLE_DIFF: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,3 +10,4 @@ fn run() {
 let ctx = true;
-let old = 1;
+let added_a = 1;
+let added_b = 2;
 let tail = false;
";

#[test]
fn mixed_in_diff_and_out_of_diff_review_findings_are_partitioned_when_inline_is_supported() {
    let mut sim = sim();
    sim.world.script_reviews(vec![ReviewReply::Verdict {
        outcome: ReviewOutcome::ChangesRequested,
        summary: "Several issues found.".into(),
        findings: mixed_findings(),
        questions: Vec::new(),
    }]);
    let number = open_with_diff(&sim, "feature/inline", SAMPLE_DIFF);
    assert!(sim.run_until(STEPS, reviewed));

    let posts = sim.world.reviews();
    assert_eq!(posts.len(), 1);
    let post = &posts[0];
    assert_eq!(post.number, number);
    assert_eq!(post.event, ReviewEvent::RequestChanges);

    assert_eq!(post.comments.len(), 2);
    assert_eq!(post.comments[0].path, "src/lib.rs");
    assert_eq!(post.comments[0].line, 10);
    assert_eq!(post.comments[0].old_line, Some(10));
    assert!(post.comments[0].body.contains("**blocker**"));
    assert!(post.comments[0].body.contains("context-line-bug"));

    assert_eq!(post.comments[1].path, "src/lib.rs");
    assert_eq!(post.comments[1].line, 12);
    assert_eq!(post.comments[1].old_line, None);
    assert!(post.comments[1].body.contains("**major**"));
    assert!(post.comments[1].body.contains("added-line-bug"));

    assert!(post.body.contains("outside-hunk-note"));
    assert!(post.body.contains("file-level-note"));
    assert!(
        post.body
            .contains("_2 findings posted inline on the diff._")
    );
    assert!(!post.body.contains("context-line-bug"));
    assert!(!post.body.contains("added-line-bug"));

    let fallback = post.fallback_body.as_deref().unwrap();
    for needle in [
        "context-line-bug",
        "added-line-bug",
        "outside-hunk-note",
        "file-level-note",
    ] {
        assert!(fallback.contains(needle), "missing {needle} in fallback");
    }
}

#[test]
fn all_findings_stay_in_body_when_provider_disables_inline_review_comments() {
    let mut sim = sim();
    sim.world.set_capabilities(ScmCapabilities {
        inline_review_comments: false,
        ..FAKE_CAPABILITIES
    });
    sim.world.script_reviews(vec![ReviewReply::Verdict {
        outcome: ReviewOutcome::ChangesRequested,
        summary: "Several issues found.".into(),
        findings: mixed_findings(),
        questions: Vec::new(),
    }]);
    let _ = open_with_diff(&sim, "feature/no-inline", SAMPLE_DIFF);
    assert!(sim.run_until(STEPS, reviewed));

    let posts = sim.world.reviews();
    assert_eq!(posts.len(), 1);
    let post = &posts[0];
    assert!(post.comments.is_empty());
    assert!(post.fallback_body.is_none());
    for needle in [
        "context-line-bug",
        "added-line-bug",
        "outside-hunk-note",
        "file-level-note",
    ] {
        assert!(post.body.contains(needle), "missing {needle} in body");
    }
}

#[test]
fn inline_review_comments_are_capped_by_severity_and_redact_secrets() {
    let mut sim = sim();
    let project_secret = "shop-prod-secret-value-987654";
    let cause = sim.engine().cause("human:operator:local");
    sim.engine()
        .set_secret(
            sim.project_id,
            "SHOP_API_KEY",
            &SecretText::new(project_secret.into()),
            &cause,
            None,
        )
        .unwrap();
    let mut diff = String::from(
        "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -0,0 +1,35 @@\n",
    );
    let mut findings = Vec::new();
    let leaked_token = "ghp_0123456789abcdef0123456789abcdef0123";
    for line in 1..=35_u32 {
        let _ = writeln!(diff, "+let v_{line} = {line};");
        let (severity, body) = match line {
            34 => (
                Severity::Blocker,
                format!("leaked {leaked_token} and {project_secret} on line 34"),
            ),
            33 => (Severity::Major, "major-33".into()),
            _ => (Severity::Nit, format!("nit-{line}")),
        };
        findings.push(Finding {
            path: Some("src/lib.rs".into()),
            line: Some(line),
            severity,
            body,
        });
    }
    sim.world.script_reviews(vec![ReviewReply::Verdict {
        outcome: ReviewOutcome::ChangesRequested,
        summary: "Too many nits and a leaked key.".into(),
        findings,
        questions: Vec::new(),
    }]);
    let _ = open_with_diff(&sim, "feature/many-findings", &diff);
    assert!(sim.run_until(STEPS, reviewed));

    let posts = sim.world.reviews();
    assert_eq!(posts.len(), 1);
    let post = &posts[0];
    assert_eq!(post.comments.len(), MAX_INLINE_COMMENTS);
    assert_eq!(post.comments[0].line, 34);
    assert_eq!(post.comments[1].line, 33);
    assert!(!post.comments[0].body.contains(leaked_token));
    assert!(!post.comments[0].body.contains(project_secret));
    assert!(post.comments[0].body.contains("«secret:github_token»"));
    assert!(post.comments[0].body.contains("«secret:SHOP_API_KEY»"));
    assert!(post.body.contains("nit-35"));
    assert!(!post.body.contains(leaked_token));
    assert!(!post.body.contains(project_secret));
    let fallback = post.fallback_body.as_deref().unwrap();
    assert!(!fallback.contains(leaked_token));
    assert!(!fallback.contains(project_secret));
    assert!(fallback.contains("«secret:github_token»"));
    assert!(fallback.contains("«secret:SHOP_API_KEY»"));
    assert!(fallback.contains("nit-35"));
}
