//! `jkb task board`: the work board, as a client of `task.board` — the same answer the Code
//! Factory work manager's Board and List views draw. Moving a task stays `jkb workflow fire`.

use std::fmt::Write as _;

use anyhow::Result;
use jkb_api::tasks::{Board, Card, Lane};
use jkb_api::{Request, Response};

use crate::ops_cli::{unexpected, Ops};

/// The longest title a line shows, in characters.
const TITLE_CHARS: usize = 60;

/// Ask for the board and print it: JSON as answered, or one block per column.
///
/// # Errors
/// The op's.
pub(crate) fn board(ops: &Ops<'_>, request: Request, by_step: bool) -> Result<()> {
    let board = match ops.call(request)? {
        Response::Board { board } => *board,
        other => return unexpected("task.board", &other),
    };
    if ops.json {
        println!("{}", serde_json::to_string_pretty(&board)?);
        return Ok(());
    }
    print!(
        "{}",
        if by_step {
            render_by_step(&board)
        } else {
            render(&board)
        }
    );
    Ok(())
}

/// A card's work state in words, after its title: nothing for one waiting or settled.
fn work_words(card: &Card) -> &'static str {
    match card
        .work
        .as_ref()
        .map(jkb_core::work_state::WorkState::as_str)
    {
        Some("active") => " (being worked on)",
        Some("claimed") => " (claimed)",
        _ => "",
    }
}

/// The lanes in board order ([`Lane`]): each real plan's steps in queue order, then Open work, then
/// No plan; each with its title.
fn lanes(board: &Board) -> Vec<(Lane, String)> {
    let mut out: Vec<(Lane, String)> = board
        .plans
        .iter()
        .flat_map(|p| {
            p.steps.iter().map(move |s| {
                (
                    Lane::Step {
                        plan: p.uid.clone(),
                        step: s.uid.clone(),
                    },
                    format!("{} › sprint {}: {}", cut(&p.title), s.number, cut(&s.text)),
                )
            })
        })
        .collect();
    // A card whose step the outline does not name (a finished plan's, without --settled) still
    // gets its lane, after the outline's.
    for c in &board.cards {
        if let Lane::Step { .. } = &c.lane {
            if !out.iter().any(|(l, _)| l == &c.lane) {
                let title = match (&c.plan, &c.step) {
                    (Some(p), Some(s)) => {
                        format!("{} › sprint {}: {}", cut(&p.title), s.number, cut(&s.text))
                    }
                    _ => "a sprint".to_owned(),
                };
                out.push((c.lane.clone(), title));
            }
        }
    }
    out.push((Lane::OpenWork, "Open work (started)".to_owned()));
    out.push((
        Lane::NoPlan,
        "No milestone (under no milestone, or in Open work and never started)".to_owned(),
    ));
    out
}

/// The board grouped by plan step (`--by-step`): one block per lane, each card with its stage.
fn render_by_step(board: &Board) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} — {} task(s), by sprint",
        board.repo.as_deref().unwrap_or("every repo"),
        board.total
    );
    for (lane, title) in lanes(board) {
        let cards: Vec<&Card> = board.cards.iter().filter(|c| c.lane == lane).collect();
        let count = board
            .facets
            .lanes
            .iter()
            .find(|l| l.lane == lane)
            .map_or(cards.len(), |l| l.count);
        let _ = writeln!(out, "\n{title} ({count})");
        for c in cards {
            let _ = write!(
                out,
                "  [{}] {}{}",
                c.column,
                line(c).trim_start().trim_end(),
                work_words(c)
            );
            out.push('\n');
        }
    }
    if board.truncated > 0 {
        let _ = writeln!(
            out,
            "\n{} more not listed (narrow with --plan, --step or --strategy)",
            board.truncated
        );
    }
    out
}

/// A title cut to [`TITLE_CHARS`].
fn cut(title: &str) -> String {
    if title.chars().count() <= TITLE_CHARS {
        return title.to_owned();
    }
    let mut s: String = title.chars().take(TITLE_CHARS - 1).collect();
    s.push('…');
    s
}

/// What a card waits on: its open dependencies, else who acts next.
fn waits(card: &Card) -> String {
    match card.hold.waits_on.split_first() {
        Some((first, [])) => format!("waits on {}", first.title),
        Some((first, rest)) => format!("waits on {} +{}", first.title, rest.len()),
        None if card.next_role.is_empty() => String::new(),
        None => format!("next: {}", card.next_role),
    }
}

fn line(card: &Card) -> String {
    let priority = card
        .priority
        .map_or_else(|| "    ".to_owned(), |p| format!("{:<4}", format!("!p{p}")));
    let holder = card
        .claimed_by
        .as_deref()
        .map_or_else(String::new, |h| format!(" [{h}]"));
    let waits = waits(card);
    let waits = if waits.is_empty() {
        String::new()
    } else {
        format!(" — {waits}")
    };
    format!(
        "  {priority}{} {}{holder}{waits}\n",
        card.hold.uid,
        cut(&card.hold.title)
    )
}

/// The board as text: one block per column, its phase and count, then a line per card.
fn render(board: &Board) -> String {
    let mut out = String::new();
    // Writing to a `String` cannot fail.
    let _ = writeln!(
        out,
        "{} — {} task(s)",
        board.repo.as_deref().unwrap_or("every repo"),
        board.total
    );
    if let Some(why) = &board.queue_unreadable {
        let _ = writeln!(
            out,
            "not in the queue's order: the work queue could not be read ({why}); listed by \
             priority, then age"
        );
    }
    for column in &board.columns {
        let cards: Vec<&Card> = board.cards.iter().filter(|c| &c.column == column).collect();
        let _ = writeln!(out, "\n{column} ({})", cards.len());
        for c in cards {
            out.push_str(&line(c));
        }
    }
    let settled = &board.settled_counts;
    let _ = writeln!(
        out,
        "\nsettled: {} landed, {} cancelled",
        settled.landed, settled.cancelled
    );
    for c in board
        .cards
        .iter()
        .filter(|c| !board.columns.contains(&c.column))
    {
        let _ = write!(out, "  ({}) {}", c.column, line(c).trim_start());
    }
    if !board.unreadable.is_empty() {
        let _ = writeln!(
            out,
            "\nstrategy unreadable ({}): no move until it can be read",
            board.unreadable.len()
        );
        for c in &board.unreadable {
            let why = c.hold.unreadable.as_deref().unwrap_or("");
            let _ = writeln!(out, "  {} {} — {why}", c.hold.uid, cut(&c.hold.title));
        }
    }
    if board.truncated > 0 {
        let _ = writeln!(
            out,
            "\n{} more not listed (narrow with --plan, --step or --strategy)",
            board.truncated
        );
    }
    out.push_str("\nmove one with `jkb workflow fire <uid> <event> --from <phase>`\n");
    out
}

#[cfg(test)]
mod tests {
    use jkb_api::tasks::{Board, Facets, SettledCounts};

    fn board(queue_unreadable: Option<&str>) -> Board {
        Board {
            repo: Some("jkb".into()),
            columns: vec!["design".into()],
            cards: Vec::new(),
            unreadable: Vec::new(),
            settled_counts: SettledCounts::default(),
            total: 0,
            truncated: 0,
            facets: Facets::default(),
            queue_unreadable: queue_unreadable.map(str::to_owned),
            plans: Vec::new(),
            offset: 0,
            finished_plans: 0,
        }
    }

    /// `--by-step` lists every step of every plan (an empty one too), then Open work, then No plan,
    /// each with its count from the board's lane facets.
    #[test]
    fn by_step_lists_each_plan_step_then_open_work_then_no_plan() {
        use jkb_api::tasks::{Lane, LaneFacet, PlanOutline, StepRef};
        let mut b = board(None);
        b.plans = vec![PlanOutline {
            uid: "plan:p".into(),
            title: "Ship".into(),
            design: "design:d".into(),
            steps: vec![
                StepRef {
                    uid: "step:1".into(),
                    text: "Build".into(),
                    number: 1,
                    finished: false,
                },
                StepRef {
                    uid: "step:2".into(),
                    text: "Polish".into(),
                    number: 2,
                    finished: false,
                },
            ],
            sessions: Vec::new(),
        }];
        b.facets.lanes = vec![LaneFacet {
            lane: Lane::NoPlan,
            count: 499,
        }];
        let text = super::render_by_step(&b);
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} in {text}"));
        assert!(at("Ship › sprint 1: Build (0)") < at("Ship › sprint 2: Polish (0)"));
        assert!(at("Ship › sprint 2: Polish (0)") < at("Open work (started) (0)"));
        assert!(at("Open work (started) (0)") < at("No milestone"));
        assert!(text.contains("never started) (499)"), "{text}");
    }

    #[test]
    fn an_unreadable_queue_is_said_never_shown_as_its_order() {
        let text = super::render(&board(Some("queue queue:jkb has unreadable metadata")));
        assert!(
            text.contains("not in the queue's order: the work queue could not be read (queue queue:jkb has unreadable metadata)"),
            "{text}"
        );
        assert!(!super::render(&board(None)).contains("queue's order"));
    }
}
