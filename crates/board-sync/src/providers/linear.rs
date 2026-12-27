use super::*;

const FIELDS: &str = "id identifier title description url createdAt priority priorityLabel state { name } assignee { name displayName url } creator { name displayName url } project { name } labels(first: 10) { nodes { name } }";

fn handle(user: &Value) -> &str {
    string(&user["url"])
        .split_once("/profiles/")
        .and_then(|(_, s)| s.split(['/', '?', '#']).next())
        .or_else(|| first(user, &["displayName", "name"]))
        .unwrap_or("unknown")
}
fn head(issue: &Value, full: bool, replies: usize) -> Value {
    let mut props = Vec::new();
    if let Some(state) = issue["state"]["name"].as_str() {
        props.push(state.into())
    }
    if issue["priority"].as_u64().is_some_and(|n| n > 0) {
        props.push(string(&issue["priorityLabel"]).into())
    }
    if issue["assignee"].is_null() {
        props.push("unassigned".to_string())
    } else {
        props.push(format!("assigned to {}", handle(&issue["assignee"])))
    }
    if let Some(name) = issue["project"]["name"].as_str() {
        props.push(name.into())
    }
    for label in rows(&issue["labels"]["nodes"]) {
        props.push(string(&label["name"]).into())
    }
    let id = string(&issue["identifier"]);
    let mut text = format!(
        "{id}: {}\n{}\n{}",
        string(&issue["title"]),
        props.join(" · "),
        string(&issue["url"])
    );
    let description = string(&issue["description"]).trim();
    if !description.is_empty() {
        text.push_str("\n\n");
        if full || description.chars().count() <= 1500 {
            text.push_str(description)
        } else {
            text.extend(description.chars().take(1500));
            text.push('…')
        }
    }
    json!({"id":id,"thread":id,"author":handle(&issue["creator"]),"text":text,"createdAt":issue["createdAt"],"replies":replies,"files":[]})
}
async fn issue(api: &Api<'_>, id: &str, limit: usize, after: Option<&str>) -> Result<Value> {
    let query="query BoardReadIssue($id:String!, $first:Int!, $after:String) { issue(id:$id) { FIELDS comments(first:$first, after:$after) { nodes { id body createdAt user { name displayName url } } pageInfo { hasNextPage endCursor } } } }".replace("FIELDS",FIELDS);
    let mut comments = Vec::new();
    let mut cursor = Value::Null;
    let issue = loop {
        let mut data = api
            .graphql(&query, json!({"id":id,"first":100,"after":cursor}))
            .await?;
        let issue = data["issue"].take();
        if issue.is_null() {
            return Err(err("channel_not_found", format!("no Linear issue {id}")));
        }
        comments.extend_from_slice(rows(&issue["comments"]["nodes"]));
        let page = &issue["comments"]["pageInfo"];
        if page["hasNextPage"] != true || !page["endCursor"].is_string() || comments.len() >= 1000 {
            break issue;
        }
        cursor = page["endCursor"].clone()
    };
    comments.sort_by(|a, b| string(&a["createdAt"]).cmp(string(&b["createdAt"])));
    let at = after
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or_default();
    let mut messages = Vec::new();
    if at == 0 {
        messages.push(head(&issue, true, comments.len()))
    }
    let thread = string(&issue["identifier"]);
    for c in comments.iter().skip(at).take(limit.min(100)) {
        messages.push(json!({"id":c["id"],"thread":thread,"author":handle(&c["user"]),"text":string(&c["body"]),"createdAt":c["createdAt"],"replies":0,"files":[]}))
    }
    let next = at.saturating_add(limit.min(100));
    let more = next < comments.len();
    Ok(
        json!({"channel":thread.split('-').next().unwrap_or(id),"name":null,"thread":thread,"messages":messages,"more":more,"next":more.then(||next.to_string())}),
    )
}
async fn team(api: &Api<'_>, key: &str) -> Result<String> {
    let data = api
        .graphql(
            "query BoardTeam($key:String!) { teams(filter:{key:{eq:$key}},first:1) { nodes { id } } }",
            json!({"key":key}),
        )
        .await?;
    data["teams"]["nodes"][0]["id"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| err("channel_not_found", format!("no Linear team {key}")))
}
pub(super) async fn read(
    api: &Api<'_>,
    target: &str,
    limit: usize,
    after: Option<&str>,
) -> Result<Value> {
    let project = Regex::new("(?i)/project/(?:[^/?#]*-)?([0-9a-f]{8,})(?:[/?#]|$)").unwrap();
    let issue_id = Regex::new("(?i)(?:^|/issue/)([A-Z0-9_]+-[0-9]+)(?:[/?#]|$)").unwrap();
    let (channel, name, filter) = if let Some(m) = project.captures(target) {
        let data=api.graphql("query BoardReadProject($slugId:String!) { projects(filter:{slugId:{eq:$slugId}},first:1) { nodes { id name url } } }",json!({"slugId":&m[1]})).await?;
        let project = &data["projects"]["nodes"][0];
        if project.is_null() {
            return Err(err(
                "channel_not_found",
                format!("no Linear project {target}"),
            ));
        }
        (
            project["url"].clone(),
            project["name"].clone(),
            json!({"project":{"id":{"eq":project["id"]}}}),
        )
    } else if let Some(m) = issue_id.captures(target.trim()) {
        return issue(api, &m[1].to_uppercase(), limit, after).await;
    } else if target
        .trim()
        .bytes()
        .all(|b| b == b'_' || b.is_ascii_alphanumeric())
    {
        let key = target.trim().to_uppercase();
        team(api, &key).await?;
        (json!(key), Value::Null, json!({"team":{"key":{"eq":key}}}))
    } else {
        return Err(err(
            "invalid_target",
            format!("not a Linear project, team or issue: {target}"),
        ));
    };
    let query="query BoardReadIssues($filter:IssueFilter,$first:Int!,$after:String) { issues(filter:$filter,first:$first,after:$after) { nodes { FIELDS comments(first:20) { nodes { id createdAt } } } pageInfo { hasNextPage endCursor } } }".replace("FIELDS",FIELDS);
    let data = api
        .graphql(
            &query,
            json!({"filter":filter,"first":limit.min(100),"after":after}),
        )
        .await?;
    let messages: Vec<_> = rows(&data["issues"]["nodes"])
        .iter()
        .map(|v| head(v, false, rows(&v["comments"]["nodes"]).len()))
        .collect();
    let page = &data["issues"]["pageInfo"];
    let more = page["hasNextPage"] == true;
    Ok(
        json!({"channel":channel,"name":name,"thread":null,"messages":messages,"more":more,"next":more.then_some(&page["endCursor"])}),
    )
}

pub(super) async fn send(api: &Api<'_>, job: &Value, rendered: &str) -> Result<Value> {
    let target = required(job, "place")?;
    let mut parts = target.split(':').skip(1);
    let team_key = parts.next().ok_or_else(|| bad("missing Linear team"))?;
    let issue = parts.next();
    let parent = parts.nth(1);
    let message = string(&job["copy"]["message"]);
    let is_comment = message != "issue" && !message.contains(':');
    match required(job, "event")? {
        "message.posted" => {
            if let Some(issue) = issue {
                let data=api.graphql("mutation BoardComment($input:CommentCreateInput!){ commentCreate(input:$input) { success comment { id } } }",json!({"input":{"issueId":issue,"parentId":parent,"body":rendered}})).await?;
                let id = required(&data["commentCreate"]["comment"], "id")?;
                return Ok(json!({"thread":target,"message":id}));
            }
            let title: String = string(&job["message"]["text"])
                .lines()
                .map(str::trim)
                .find(|s| !s.is_empty())
                .unwrap_or("Board")
                .chars()
                .take(255)
                .collect();
            let team_id = team(api, team_key).await?;
            let data=api.graphql("mutation BoardIssue($input:IssueCreateInput!){ issueCreate(input:$input) { success issue { id } } }",json!({"input":{"teamId":team_id,"title":title,"description":rendered}})).await?;
            let id = required(&data["issueCreate"]["issue"], "id")?;
            return Ok(json!({"thread":format!("{target}:{id}"),"message":"issue"}));
        }
        "message.edited" if message == "issue" => {
            api.graphql("mutation BoardEditIssue($id:String!,$input:IssueUpdateInput!){ issueUpdate(id:$id,input:$input) { success } }",json!({"id":issue,"input":{"description":rendered}})).await?;
        }
        "message.edited" if is_comment => {
            api.graphql("mutation BoardEdit($id:String!,$input:CommentUpdateInput!){ commentUpdate(id:$id,input:$input) { success } }",json!({"id":message,"input":{"body":rendered}})).await?;
        }
        "message.deleted" if is_comment => {
            api.graphql(
                "mutation BoardDelete($id:String!){ commentDelete(id:$id) { success } }",
                json!({"id":message}),
            )
            .await?;
        }
        "reaction.added" if is_comment => {
            api.graphql("mutation BoardReaction($input:ReactionCreateInput!){ reactionCreate(input:$input) { success } }",json!({"input":{"commentId":message,"emoji":job["emoji"]}})).await?;
        }
        _ => {}
    }
    Ok(json!({}))
}
