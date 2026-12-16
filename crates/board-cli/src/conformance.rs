use super::*;
pub async fn check(a: &Args, api: &Api) -> Result<u8> {
    // An unreachable or unauthorized board is a command failure, separate from
    // protocol check failures. Reuse the original handle, including its scope.
    api.get("/me", &[]).await?;
    let report =
        board_conformance::run_for(&api.board, a.get("channel").unwrap_or("conformance")).await?;
    let mut sections = vec![];
    let mut group = "";
    let checks = items(&report, "checks");
    for check in checks {
        if group != str_at(check, "group") {
            group = str_at(check, "group");
            if !sections.is_empty() {
                sections.push(String::new())
            }
            sections.push(group.into())
        }
        sections.push(format!(
            "  {:7}  {}",
            str_at(check, "status"),
            str_at(check, "name")
        ));
        if let Some(detail) = check["detail"].as_str() {
            sections.push(format!("           {detail}"))
        }
    }
    let counts = ["passed", "skipped", "failed"]
        .iter()
        .filter_map(|&status| {
            let n = checks.iter().filter(|v| v["status"] == status).count();
            (n > 0 || status == "passed").then(|| format!("{n} {status}"))
        })
        .collect::<Vec<_>>();
    let code = u8::from(report["ok"] != true);
    a.output(
        report,
        format!("{}\n\n{}", sections.join("\n"), counts.join(", ")),
    );
    Ok(code)
}
