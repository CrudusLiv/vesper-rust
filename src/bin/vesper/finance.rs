use std::path::Path;

// Python's finance/tracker.py: the single source of truth for the currency label.
const CURRENCY: &str = "RM";
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

pub struct Stamp {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
}

struct Row {
    ts: String,
    amount: f64,
    kind: String,
    category: String,
}

pub fn log(
    vault: &Path,
    amount: f64,
    category: &str,
    note: &str,
    kind: &str,
    now: &Stamp,
) -> Result<String, String> {
    if kind != "expense" && kind != "income" {
        return Err(format!("kind must be 'expense' or 'income', got {kind:?}"));
    }
    let dir = vault.join("finance");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stem = format!("{:04}-{:02}", now.year, now.month);
    let file = dir.join(format!("{stem}.md"));
    if !file.exists() {
        std::fs::write(&file, month_header(now)).map_err(|e| e.to_string())?;
    }

    let row = format!(
        "| {:02}-{:02} {:02}:{:02} | {CURRENCY} {} | {kind} | `{category}` | {} |",
        now.month,
        now.day,
        now.hour,
        now.minute,
        money(amount),
        note.replace('|', "\\|")
    );
    let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
    let text = refresh_summary(&insert_row(&text, &row));
    let text = refresh_timeline(&text, &dir, &stem);
    std::fs::write(&file, &text).map_err(|e| e.to_string())?;

    // A new month file changes its neighbours' prev/next links too.
    let (prev, next) = neighbours(&dir, &stem);
    for neighbour in [prev, next].into_iter().flatten() {
        let path = dir.join(format!("{neighbour}.md"));
        if let Ok(other) = std::fs::read_to_string(&path) {
            let _ = std::fs::write(&path, refresh_timeline(&other, &dir, &neighbour));
        }
    }

    let rows = parse_rows(&text);
    let total = |pick: &dyn Fn(&Row) -> bool| {
        rows.iter()
            .filter(|r| pick(r))
            .map(|r| r.amount)
            .sum::<f64>()
    };
    Ok(if kind == "expense" {
        let month_total = total(&|r| r.kind == kind);
        let category_total = total(&|r| r.kind == kind && r.category == category);
        format!(
            "Logged {CURRENCY}{amount:.2} under {category}. {CURRENCY}{month_total:.2} spent this month \
             ({CURRENCY}{category_total:.2} in {category})."
        )
    } else {
        format!("Logged {CURRENCY}{amount:.2} income under {category}.")
    })
}

// One day's entries ("YYYY-MM-DD") for the nightly vault rollup, like Python's day_summary().
pub fn day_summary(vault: &Path, day: &str) -> String {
    let (Some(month), Some(md)) = (day.get(..7), day.get(5..10)) else {
        return String::new();
    };
    let Ok(text) = std::fs::read_to_string(vault.join(format!("finance/{month}.md"))) else {
        return String::new();
    };
    let rows: Vec<Row> = parse_rows(&text)
        .into_iter()
        .filter(|r| r.ts.starts_with(md))
        .collect();
    if rows.is_empty() {
        return String::new();
    }
    let spent: f64 = rows
        .iter()
        .filter(|r| r.kind == "expense")
        .map(|r| r.amount)
        .sum();
    let mut lines = vec![format!("{CURRENCY}{spent:.2} spent today")];
    if rows.iter().any(|r| r.kind == "income") {
        let income: f64 = rows
            .iter()
            .filter(|r| r.kind == "income")
            .map(|r| r.amount)
            .sum();
        lines.push(format!("  income: {CURRENCY}{income:.2}"));
    }
    let mut by_category: Vec<(String, f64)> = Vec::new();
    for row in rows.iter().filter(|r| r.kind == "expense") {
        match by_category.iter_mut().find(|(c, _)| *c == row.category) {
            Some((_, sum)) => *sum += row.amount,
            None => by_category.push((row.category.clone(), row.amount)),
        }
    }
    by_category.sort_by(|a, b| b.1.total_cmp(&a.1));
    lines.extend(
        by_category
            .iter()
            .map(|(c, a)| format!("  {c}: {CURRENCY}{a:.2}")),
    );
    lines.join("\n")
}

fn month_header(now: &Stamp) -> String {
    let month = format!("{:04}-{:02}", now.year, now.month);
    let name = MONTHS[usize::from(now.month.clamp(1, 12)) - 1];
    format!(
        "---\ntype: finance\nmonth: {month}\ncurrency: {CURRENCY}\ntags: [finance]\n---\n\n\
         # Finance — {name} {}\n\n## Summary\n\n_(no entries yet)_\n\n## Entries\n\n\
         | Date | Amount | Type | Category | Note |\n|---|---:|---|---|---|\n\n\
         ## Timeline\n\n[[Finances|all months]]\n",
        now.year
    )
}

// 1234.5 -> "1,234.50", like Python's f"{x:,.2f}".
fn money(amount: f64) -> String {
    let fixed = format!("{:.2}", amount.abs());
    let (whole, cents) = fixed.split_once('.').unwrap_or((&fixed, "00"));
    let mut grouped = String::new();
    for (i, digit) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let sign = if amount < 0.0 { "-" } else { "" };
    format!("{sign}{grouped}.{cents}")
}

// Body of a "## " section: after its heading line, up to the next "## " line or EOF.
fn section_bounds(text: &str, heading: &str) -> Option<(usize, usize)> {
    let idx = text.find(heading)?;
    let start = text[idx..].find('\n').map_or(text.len(), |nl| idx + nl + 1);
    let end = if text[start..].starts_with("## ") {
        start
    } else {
        text[start..]
            .find("\n## ")
            .map_or(text.len(), |i| start + i + 1)
    };
    Some((start, end))
}

fn replace_section(text: &str, heading: &str, body: &str) -> String {
    let body = format!("{}\n\n", body.trim_end());
    match section_bounds(text, heading) {
        None => format!("{}\n\n{heading}\n\n{body}", text.trim_end()),
        Some((start, end)) => format!("{}\n\n{body}{}", text[..start].trim_end(), &text[end..]),
    }
}

fn insert_row(text: &str, row: &str) -> String {
    let Some((start, end)) = section_bounds(text, "## Entries") else {
        return format!("{}\n{row}\n", text.trim_end());
    };
    let mut lines: Vec<&str> = text[start..end].lines().collect();
    let last_data = lines
        .iter()
        .rposition(|l| l.starts_with('|') && !l.contains("---") && !l.contains("Date"));
    let separator = lines
        .iter()
        .position(|l| l.starts_with('|') && l.contains("---"));
    let Some(after) = last_data.or(separator) else {
        return text.to_string();
    };
    lines.insert(after + 1, row);
    format!(
        "{}{}\n\n{}",
        &text[..start],
        lines.join("\n").trim_end(),
        &text[end..]
    )
}

fn parse_rows(text: &str) -> Vec<Row> {
    let Some((start, end)) = section_bounds(text, "## Entries") else {
        return Vec::new();
    };
    text[start..end]
        .lines()
        .filter_map(|line| {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            if cells.len() < 6 || !cells[0].is_empty() {
                return None;
            }
            let amount = cells[2]
                .trim_start_matches(CURRENCY)
                .trim()
                .replace(',', "")
                .parse()
                .ok()?;
            let kind = cells[3];
            (kind == "expense" || kind == "income").then(|| Row {
                ts: cells[1].to_string(),
                amount,
                kind: kind.to_string(),
                category: cells[4].trim_matches('`').to_string(),
            })
        })
        .collect()
}

fn refresh_summary(text: &str) -> String {
    let rows = parse_rows(text);
    let expenses: Vec<&Row> = rows.iter().filter(|r| r.kind == "expense").collect();
    let mut lines = Vec::new();
    if expenses.is_empty() {
        lines.push("_(no entries yet)_".to_string());
    } else {
        let total: f64 = expenses.iter().map(|r| r.amount).sum();
        let mut by_category: Vec<(String, f64)> = Vec::new();
        for row in &expenses {
            match by_category.iter_mut().find(|(c, _)| *c == row.category) {
                Some((_, sum)) => *sum += row.amount,
                None => by_category.push((row.category.clone(), row.amount)),
            }
        }
        by_category.sort_by(|a, b| b.1.total_cmp(&a.1));
        let plural = if by_category.len() == 1 { "y" } else { "ies" };
        lines.push(format!("> [!summary] {CURRENCY} {}", money(total)));
        lines.push(format!(
            "> {} entries across {} categor{plural} this month.",
            expenses.len(),
            by_category.len()
        ));
        lines.push(String::new());
        lines.push("| Category | Amount | Share |".into());
        lines.push("|---|---:|---:|".into());
        for (category, amount) in &by_category {
            let share = if total != 0.0 {
                amount / total * 100.0
            } else {
                0.0
            };
            lines.push(format!(
                "| `{category}` | {CURRENCY} {} | {share:.1}% |",
                money(*amount)
            ));
        }
    }
    let income: f64 = rows
        .iter()
        .filter(|r| r.kind == "income")
        .map(|r| r.amount)
        .sum();
    if rows.iter().any(|r| r.kind == "income") {
        lines.push(String::new());
        lines.push(format!("**Income:** {CURRENCY} {}", money(income)));
    }
    replace_section(text, "## Summary", &lines.join("\n"))
}

fn neighbours(dir: &Path, stem: &str) -> (Option<String>, Option<String>) {
    let mut months: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|n| {
            let month = n.strip_suffix(".md")?;
            let ok = month.len() == 7 && crate::context::is_date(&format!("{month}-01"));
            ok.then(|| month.to_string())
        })
        .collect();
    months.sort();
    let Some(i) = months.iter().position(|m| m == stem) else {
        return (None, None);
    };
    (
        i.checked_sub(1).map(|p| months[p].clone()),
        months.get(i + 1).cloned(),
    )
}

fn refresh_timeline(text: &str, dir: &Path, stem: &str) -> String {
    let (prev, next) = neighbours(dir, stem);
    let mut parts = Vec::new();
    if let Some(prev) = prev {
        parts.push(format!("← [[{prev}]]"));
    }
    parts.push("[[Finances|all months]]".into());
    if let Some(next) = next {
        parts.push(format!("[[{next}]] →"));
    }
    replace_section(text, "## Timeline", &parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_groups_thousands() {
        assert_eq!(money(1234.5), "1,234.50");
        assert_eq!(money(12.0), "12.00");
        assert_eq!(money(1_000_000.0), "1,000,000.00");
    }

    #[test]
    fn log_appends_rows_and_rebuilds_summary_and_timelines() {
        let vault = std::env::temp_dir().join(format!("vesper-fin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&vault);
        std::fs::create_dir_all(vault.join("finance")).unwrap();
        let oct = Stamp {
            year: 2026,
            month: 10,
            day: 2,
            hour: 9,
            minute: 0,
        };
        std::fs::write(vault.join("finance/2026-10.md"), month_header(&oct)).unwrap();
        let now = Stamp {
            year: 2026,
            month: 11,
            day: 30,
            hour: 13,
            minute: 5,
        };

        assert_eq!(
            log(&vault, 12.5, "food", "lunch | rice", "expense", &now).unwrap(),
            "Logged RM12.50 under food. RM12.50 spent this month (RM12.50 in food)."
        );
        log(&vault, 1234.0, "rent", "", "expense", &now).unwrap();
        assert_eq!(
            log(&vault, 3000.0, "salary", "", "income", &now).unwrap(),
            "Logged RM3000.00 income under salary."
        );

        let nov = std::fs::read_to_string(vault.join("finance/2026-11.md")).unwrap();
        assert!(nov.contains("# Finance — November 2026"));
        assert!(nov.contains("| 11-30 13:05 | RM 12.50 | expense | `food` | lunch \\| rice |"));
        assert!(
            nov.contains("> [!summary] RM 1,246.50\n> 2 entries across 2 categories this month.")
        );
        assert!(nov.contains("| `rent` | RM 1,234.00 | 99.0% |\n| `food` | RM 12.50 | 1.0% |"));
        assert!(nov.contains("**Income:** RM 3,000.00"));
        assert!(nov.contains("## Timeline\n\n← [[2026-10]] · [[Finances|all months]]\n"));
        let october = std::fs::read_to_string(vault.join("finance/2026-10.md")).unwrap();
        assert!(october.contains("## Timeline\n\n[[Finances|all months]] · [[2026-11]] →\n"));
        assert!(log(&vault, 1.0, "x", "", "gift", &now).is_err());
        std::fs::remove_dir_all(&vault).unwrap();
    }
}
