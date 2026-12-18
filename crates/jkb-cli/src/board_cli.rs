//! `jkb task board`: the work board, as a client of `task.board` — the same answer the Code
//! Factory work manager's Board and List views draw. Moving a task stays `jkb workflow fire`.

use std::fmt::Write as _;

use anyhow::Result;
use jkb_api::tasks::{Board, Card};
use jkb_api::{Request, Response};

use crate::ops_cli::{unexpected, Ops};

/// The longest title a line shows, in characters.
const TITLE_CHARS: usize = 60;

/// Ask for the board and print it: JSON as answered, or one block per column.
///
/// # Errors
/// The op's.
pub(crate) fn board(ops: &Ops<'_>, request: Request) -> Result<()> {
    let board = match ops.call(request)? {
        Response::Board { board } => *board,
        other => return unexpected("task.board", &other),
    };
    if ops.json {
        println!("{}", serde_json::to_string_pretty(&board)?);
        return Ok(());
    }
    print!("{}", render(&board));
    Ok(())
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
        }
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
