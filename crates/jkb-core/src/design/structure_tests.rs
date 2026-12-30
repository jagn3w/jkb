//! The page-shape check: [`structure_problems`] and the ratchet that phases it in.
//!
//! Whether today's generated `docs/` pass with the ratchet as committed is not a crate test here:
//! crate tests never read `docs/` (a docs-only change selects no crate in the fast tier, and
//! `scripts/tests/dev-scripts.test.sh` refuses a crate read under it). Both tiers and CI hold it in
//! their `jkb design export --check` step, which runs whatever the change.

use super::{structure_problems, PAGE_SECTIONS, SPEC_ONLY_HEADINGS, STRUCTURE_RATCHET};

fn words_of(n: usize) -> String {
    vec!["w"; n].join(" ")
}

/// A record whose one page holds `page` under `## P`.
fn record(page: &str) -> String {
    format!("# R\n\nWhat the record covers.\n\n## P\n\n{page}")
}

/// The problems of `body` as an unratcheted file.
fn problems(body: &str) -> Vec<String> {
    structure_problems("docs/x.md", body)
}

/// Whether some problem holds every one of `needles`.
fn reported(problems: &[String], needles: &[&str]) -> bool {
    problems
        .iter()
        .any(|p| needles.iter().all(|n| p.contains(n)))
}

/// Rules `A` to `D`, each a `###` with one sentence.
const FOUR_RULES: &str = "### A\n\nA.\n\n### B\n\nB.\n\n### C\n\nC.\n\n### D\n\nD.\n\n";

#[test]
fn a_page_in_skeleton_order_has_no_problems() {
    // Every optional section absent: a lead and up to three rules is a page.
    let bare = record("What it is.\n\n### A rule\n\nThe decision. Its why.\n");
    assert_eq!(problems(&bare), Vec::<String>::new());
    // Every section present, in order, around four rules.
    let full = record(&format!(
        "What it is, who reads it, and what is not here.\n\n\
         ### Terms\n\n- claim: who holds a task.\n\n\
         ### How it works\n\nA short story naming A, B, C and D.\n\n\
         {FOUR_RULES}\
         ### Code and interfaces\n\n- `claim.rs`: A.\n\n\
         ### Operating it\n\nRun `jkb doctor`.\n\n\
         ```sh\n# a comment, not a heading\njkb doctor --fix\n```\n\n\
         ### Known limits\n\n- Not guarded yet: task:x.\n\n\
         ### Rejected\n\n- A TTL: owners do not expire.\n- A heartbeat: it\n  needs a daemon.\n"
    ));
    assert_eq!(problems(&full), Vec::<String>::new());
    // Fixed headings are matched without regard to case.
    let cased = record("Lead.\n\n### how it works\n\nStory.\n\n### Rule\n\nR.\n");
    assert_eq!(problems(&cased), Vec::<String>::new());
    // Several records and pages in one file, each judged on its own.
    let two = format!("{bare}\n## Q\n\nAnother lead.\n\n### Its rule\n\nR.\n");
    assert_eq!(problems(&two), Vec::<String>::new());
}

#[test]
fn a_fixed_section_out_of_order_or_repeated_is_reported() {
    let swapped = record("Lead.\n\n### Rejected\n\n- X: no.\n\n### Known limits\n\n- Y.\n");
    let p = problems(&swapped);
    assert!(
        reported(
            &p,
            &[
                "docs/x.md › P:",
                "`### Known limits` comes after `### Rejected`"
            ]
        ),
        "{p:?}"
    );
    let repeated = record("Lead.\n\n### Terms\n\n- a: b.\n\n### Terms\n\n- c: d.\n");
    let p = problems(&repeated);
    assert!(reported(&p, &["`### Terms` is repeated"]), "{p:?}");
    // Terms after a rule is out of order too: the rules come after How it works.
    let late = record("Lead.\n\n### A rule\n\nR.\n\n### Terms\n\n- a: b.\n");
    let p = problems(&late);
    assert!(
        reported(&p, &["`### Terms` comes after the rule `### A rule`"]),
        "{p:?}"
    );
}

#[test]
fn a_rule_after_code_and_interfaces_is_reported() {
    let after = record("Lead.\n\n### Code and interfaces\n\n- `x.rs`\n\n### Late rule\n\nR.\n");
    let p = problems(&after);
    assert!(
        reported(
            &p,
            &["the rule `### Late rule` comes after `### Code and interfaces`"]
        ),
        "{p:?}"
    );
    // After any later fixed section too.
    let after_limits = record("Lead.\n\n### Known limits\n\n- y\n\n### Late rule\n\nR.\n");
    let p = problems(&after_limits);
    assert!(
        reported(
            &p,
            &["the rule `### Late rule` comes after `### Known limits`"]
        ),
        "{p:?}"
    );
    // And before How it works, when the page has one.
    let early = record("Lead.\n\n### Early rule\n\nR.\n\n### How it works\n\nStory.\n");
    let p = problems(&early);
    assert!(
        reported(
            &p,
            &["`### How it works` comes after the rule `### Early rule`"]
        ),
        "{p:?}"
    );
}

#[test]
fn how_it_works_is_required_from_four_rules() {
    let three = record("Lead.\n\n### A\n\nA.\n\n### B\n\nB.\n\n### C\n\nC.\n");
    assert_eq!(problems(&three), Vec::<String>::new());
    let four = record(&format!("Lead.\n\n{FOUR_RULES}"));
    let p = problems(&four);
    assert!(
        reported(&p, &["4 rules and no `### How it works`"]),
        "{p:?}"
    );
    let told = record(&format!(
        "Lead.\n\n### How it works\n\nStory.\n\n{FOUR_RULES}"
    ));
    assert_eq!(problems(&told), Vec::<String>::new());
    // A fixed section is not a rule, and neither is a `####` under a rule.
    let fixed = record(
        "Lead.\n\n### A\n\nA.\n\n#### A detail\n\nD.\n\n### B\n\nB.\n\n### C\n\nC.\n\n\
         ### Known limits\n\n- y\n",
    );
    assert_eq!(problems(&fixed), Vec::<String>::new());
}

#[test]
fn a_missing_or_long_lead_is_reported() {
    let none = record("### A rule\n\nR.\n");
    let p = problems(&none);
    assert!(reported(&p, &["docs/x.md › P:", "has no lead"]), "{p:?}");
    let at = record(&format!("{}\n\n### A rule\n\nR.\n", words_of(120)));
    assert_eq!(problems(&at), Vec::<String>::new());
    // Over the cap even when no one paragraph is long.
    let over = record(&format!(
        "{}\n\n{}\n\n### A rule\n\nR.\n",
        words_of(60),
        words_of(61)
    ));
    let p = problems(&over);
    assert!(reported(&p, &["its lead is 121 words, over 120"]), "{p:?}");
}

#[test]
fn a_record_lead_over_300_words_is_reported() {
    let page = "\n\n## P\n\nLead.\n";
    let long = |n: usize| format!("# R\n\n{}\n\n{}{page}", words_of(150), words_of(n - 150));
    assert_eq!(problems(&long(300)), Vec::<String>::new());
    let p = problems(&long(301));
    assert!(
        reported(
            &p,
            &["docs/x.md › R:", "the record's lead is 301 words, over 300"]
        ),
        "{p:?}"
    );
    // A `###` directly under the record, outside any page.
    let loose = format!("# R\n\nCovers.\n\n### Stray\n\nS.{page}");
    let p = problems(&loose);
    assert!(
        reported(
            &p,
            &[
                "docs/x.md › R:",
                "`### Stray` sits directly under the `#` heading"
            ]
        ),
        "{p:?}"
    );
    // A body with no `#` heading is no record: only its pages are judged.
    assert_eq!(problems(&words_of(400)), Vec::<String>::new());
}

#[test]
fn a_spec_heading_on_a_wiki_page_is_reported() {
    for h in SPEC_ONLY_HEADINGS {
        for (level, body) in [
            (2, format!("# R\n\nCovers.\n\n## {h}\n\nLead.\n")),
            (3, record(&format!("Lead.\n\n### {h}\n\nText.\n"))),
            (
                4,
                record(&format!("Lead.\n\n### A rule\n\nR.\n\n#### {h}\n\nText.\n")),
            ),
        ] {
            let p = problems(&body);
            let heading = format!("`{} {h}` is a tech spec's section", "#".repeat(level));
            assert!(reported(&p, &[&heading]), "{h} at {level}: {p:?}");
        }
        // Matched without regard to case.
        let lower = record(&format!("Lead.\n\n### {}\n\nText.\n", h.to_lowercase()));
        assert!(!problems(&lower).is_empty(), "{h} in lower case");
    }
    // A heading that only begins like one is a rule.
    let rule = record("Lead.\n\n### Plan files are items\n\nR.\n");
    assert_eq!(problems(&rule), Vec::<String>::new());
}

#[test]
fn a_long_prose_block_is_reported_but_code_tables_and_lists_are_not() {
    let wrapped = |n: usize| {
        vec!["w"; n]
            .chunks(10)
            .map(|c| c.join(" "))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let at = record(&format!("Lead.\n\n### A rule\n\n{}\n", wrapped(200)));
    assert_eq!(problems(&at), Vec::<String>::new());
    let over = record(&format!("Lead.\n\n### A rule\n\n{}\n", wrapped(201)));
    let p = problems(&over);
    assert!(
        reported(&p, &["a prose block of 201 words, over 200", "(\"w w w"]),
        "{p:?}"
    );
    // A blank line ends a block.
    let two = record(&format!(
        "Lead.\n\n### A rule\n\n{}\n\n{}\n",
        wrapped(150),
        wrapped(150)
    ));
    assert_eq!(problems(&two), Vec::<String>::new());
    // Fenced code, tables and lists are not prose, nor is a list's indented continuation.
    let code = format!("```\n{}\n```", wrapped(300));
    let tilde = format!("~~~~text\n{}\n```\n~~~~", wrapped(300));
    let table = format!("| a | b |\n|---|---|\n| {} | x |", words_of(300));
    let list = format!("- {}\n- {}", wrapped(150), wrapped(150));
    let numbered = format!("1. {}\n2) {}", words_of(150), words_of(150));
    let continued = format!("- Item.\n\n  {}", wrapped(300));
    let intro = format!("The parts:\n- {}", wrapped(300));
    for (what, block) in [
        ("code", code),
        ("a tilde fence", tilde),
        ("a table", table),
        ("a list", list),
        ("a numbered list", numbered),
        ("a continuation", continued),
        ("a list under an intro line", intro),
    ] {
        let body = record(&format!("Lead.\n\n### A rule\n\n{block}\n\nAfter.\n"));
        assert_eq!(problems(&body), Vec::<String>::new(), "{what}");
    }
    // A long lead paragraph is reported as both.
    let lead = record(&format!("{}\n", words_of(201)));
    let p = problems(&lead);
    assert!(reported(&p, &["a prose block of 201 words"]), "{p:?}");
    assert!(reported(&p, &["its lead is 201 words"]), "{p:?}");
}

#[test]
fn rejected_must_be_a_list() {
    let list = record(
        "Lead.\n\n### Rejected\n\n- A: why.\n- B: a why that\n  wraps.\n- C: one that\nruns on lazily.\n\n- D: after a blank.\n",
    );
    assert_eq!(problems(&list), Vec::<String>::new());
    for (what, section) in [
        ("prose", "We rejected A because it fails."),
        ("prose after the list", "- A: why.\n\nAnd a paragraph."),
        ("code", "```\nx\n```"),
        ("a heading", "#### Why\n\n- A: why."),
        ("nothing", ""),
    ] {
        let body = record(&format!("Lead.\n\n### Rejected\n\n{section}\n"));
        let p = problems(&body);
        assert!(
            reported(&p, &["`### Rejected`", "it is a list"]),
            "{what}: {p:?}"
        );
    }
}

#[test]
fn a_ratchet_entry_exempts_its_page_only() {
    let (path, title) = STRUCTURE_RATCHET[0];
    let bad = "### A rule\n\nNo lead above.\n";
    let body = format!("# R\n\nCovers.\n\n## {title}\n\n{bad}\n## Other page\n\n{bad}");
    let p = structure_problems(path, &body);
    assert!(
        !p.iter().any(|m| m.contains(&format!("› {title}:"))),
        "the ratcheted page is exempt: {p:?}"
    );
    assert!(reported(&p, &["› Other page:", "has no lead"]), "{p:?}");
    // In its own file only: the same heading elsewhere is held to the shape.
    let p = structure_problems("docs/elsewhere.md", &body);
    assert!(
        reported(&p, &[&format!("› {title}:"), "has no lead"]),
        "{p:?}"
    );
}

#[test]
fn a_stale_ratchet_entry_is_reported() {
    let (path, title) = STRUCTURE_RATCHET[0];
    let conforms = format!("# R\n\nCovers.\n\n## {title}\n\nA lead.\n");
    let p = structure_problems(path, &conforms);
    assert!(
        reported(
            &p,
            &[
                &format!("{path} › {title}:"),
                "has the page shape now",
                "stale"
            ]
        ),
        "{p:?}"
    );
    let gone = "# R\n\nCovers.\n\n## Renamed\n\nA lead.\n";
    let p = structure_problems(path, gone);
    assert!(
        reported(
            &p,
            &[
                &format!("{path} › {title}:"),
                "no such page any more",
                "stale"
            ]
        ),
        "{p:?}"
    );
}

/// The designers' templates state the page shape with every fixed section, in its canonical order,
/// and every spec section the check refuses, so the templates and the check cannot drift apart.
#[test]
fn the_designer_templates_name_every_page_section() {
    for name in ["jkb-designer", "swarm-designer"] {
        let text = &crate::workflow::agents::packaged()
            .unwrap()
            .iter()
            .find(|a| a.name == name)
            .unwrap_or_else(|| panic!("{name} is packaged"))
            .def
            .template;
        let mut at = 0;
        for section in PAGE_SECTIONS {
            let needle = format!("`### {section}`");
            let found = text[at..]
                .find(&needle)
                .unwrap_or_else(|| panic!("{name} names {needle} after the one before it"));
            at += found + needle.len();
        }
        for needle in ["jkb design export --check", "lead"] {
            assert!(text.contains(needle), "{name}: {needle}");
        }
        // The refused spec sections are listed whole, in the check's order: a designer working from
        // a shorter list keeps a refused heading and learns of it only at `export --check`.
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let lead_in = "A page never carries a spec's sections, at any heading level (";
        let listed = flat
            .split_once(lead_in)
            .and_then(|(_, rest)| rest.split_once(')'))
            .unwrap_or_else(|| panic!("{name} lists the refused spec sections after {lead_in:?}"))
            .0;
        assert_eq!(
            listed.split(", ").collect::<Vec<_>>(),
            SPEC_ONLY_HEADINGS,
            "{name} lists every refused spec section"
        );
    }
}
