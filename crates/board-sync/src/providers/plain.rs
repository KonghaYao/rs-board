use super::*;

const ACTOR: &str = "__typename ... on UserActor { userId } ... on MachineUserActor { machineUserId } ... on CustomerActor { customerId } ... on DeletedCustomerActor { customerId }";
const FIELDS: &str = "id ref url title description priority status tier { name } labels { labelType { name } } createdBy { ACTOR }";
const TIMELINE:&str="timelineEntries(first:$first,after:$after) { edges { node { id timestamp { iso8601 } llmText actor { ACTOR } entry {
    __typename
    ... on EmailEntry { email: markdownContent emailText: textContent FILES }
    ... on ChatEntry { chat: text FILES }
    ... on NoteEntry { note: markdown noteText: text FILES }
    ... on SlackMessageEntry { slack: text FILES }
    ... on SlackReplyEntry { slack: text FILES }
    ... on MSTeamsMessageEntry { teams: markdownContent teamsText: text FILES }
    ... on DiscordMessageEntry { discord: markdownContent FILES }
} } } pageInfo { hasNextPage endCursor } }";

async fn name(api: &Api<'_>, actor: &Value, names: &mut BTreeMap<String, String>) -> String {
    let Some(field) = ["user", "machineUser", "customer"]
        .into_iter()
        .find(|f| actor[format!("{f}Id")].is_string())
    else {
        return "Plain".into();
    };
    let id = string(&actor[format!("{field}Id")]);
    if let Some(existing) = names.get(id) {
        return existing.clone();
    }
    let q = format!("query BoardPlainActor($id:ID!) {{ {field}({field}Id:$id) {{ fullName }} }}");
    let data = api.graphql(&q, json!({"id":id})).await.unwrap_or_default();
    let value = data[field]["fullName"].as_str().unwrap_or(id).to_owned();
    names.insert(id.to_owned(), value.clone());
    value
}
pub(super) async fn file(api: &Api<'_>, attachment: &Value) -> Value {
    let query = "mutation BoardFile($input:CreateAttachmentDownloadUrlInput!) { createAttachmentDownloadUrl(input:$input) { attachmentDownloadUrl { downloadUrl } attachmentVirusScanResult } }";
    let data = api
        .graphql(query, json!({"input":{"attachmentId":attachment["id"]}}))
        .await
        .unwrap_or_default();
    let result = &data["createAttachmentDownloadUrl"];
    let url = (result["attachmentVirusScanResult"] != "INFECTED")
        .then_some(&result["attachmentDownloadUrl"]["downloadUrl"]);
    json!({"name":attachment["fileName"],"url":url})
}
pub(super) async fn read(
    api: &Api<'_>,
    _key: &str,
    target: &str,
    limit: usize,
    after: Option<&str>,
) -> Result<Value> {
    let by_id = Regex::new("(?:^|/thread/)(th_[a-zA-Z0-9]+)(?:$|[/?#])").unwrap();
    let (selector, variables) = if let Some(found) = by_id.captures(target) {
        (
            "$id:ID!",
            json!({"id":&found[1],"first":limit.min(100),"after":after}),
        )
    } else if Regex::new("(?i)^T-[0-9]+$")
        .unwrap()
        .is_match(target.trim())
    {
        (
            "$ref:String!",
            json!({"ref":target.trim().to_uppercase(),"first":limit.min(100),"after":after}),
        )
    } else {
        return Err(err(
            "invalid_target",
            format!("not a Plain thread ID, reference, or link: {target}"),
        ));
    };
    let by_ref = variables["ref"].is_string();
    let call = if by_ref {
        "threadByRef(ref:$ref)"
    } else {
        "thread(threadId:$id)"
    };
    let query=format!("query BoardPlainRead({selector},$first:Int!,$after:String) {{ {call} {{ {FIELDS} {TIMELINE} }} }}").replace("ACTOR",ACTOR).replace("FILES","attachments { id fileName }");
    let data = api.graphql(&query, variables).await?;
    let thread = &data[if by_ref { "threadByRef" } else { "thread" }];
    if thread.is_null() {
        return Err(err(
            "channel_not_found",
            format!("no Plain thread {target}"),
        ));
    }
    let mut messages = Vec::new();
    let mut names = BTreeMap::new();
    if after.is_none() {
        let mut props = vec![string(&thread["status"]).to_lowercase()];
        if let Some(priority) = thread["priority"]
            .as_u64()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| ["urgent", "high", "normal", "low"].get(n as usize))
        {
            props.push(priority.to_string())
        }
        if let Some(tier) = thread["tier"]["name"].as_str() {
            props.push(tier.into())
        }
        for label in rows(&thread["labels"]) {
            props.push(string(&label["labelType"]["name"]).into())
        }
        let mut text = format!(
            "{}: {}\n{}\n{}",
            string(&thread["ref"]),
            string(&thread["title"]),
            props.join(" · "),
            string(&thread["url"])
        );
        if let Some(desc) = first(thread, &["description"]) {
            text.push_str("\n\n");
            text.push_str(desc.trim())
        }
        let author = name(api, &thread["createdBy"], &mut names).await;
        messages.push(json!({"id":thread["id"],"thread":thread["id"],"author":author,"text":text,"createdAt":null,"replies":0,"files":[]}))
    }
    for edge in rows(&thread["timelineEntries"]["edges"]) {
        let node = &edge["node"];
        let entry = &node["entry"];
        let text = first(
            entry,
            &[
                "email",
                "emailText",
                "chat",
                "note",
                "noteText",
                "slack",
                "teams",
                "teamsText",
                "discord",
            ],
        )
        .or_else(|| first(node, &["llmText"]))
        .unwrap_or_default();
        let mut files = Vec::new();
        for attachment in rows(&entry["attachments"]) {
            files.push(file(api, attachment).await);
        }
        if text.is_empty() && files.is_empty() {
            continue;
        }
        let author = name(api, &node["actor"], &mut names).await;
        messages.push(json!({"id":node["id"],"thread":thread["id"],"author":author,"text":text,"createdAt":node["timestamp"]["iso8601"],"replies":0,"files":files}));
    }
    let page = &thread["timelineEntries"]["pageInfo"];
    let more = page["hasNextPage"] == true;
    let workspace = if api.options["workspaceId"].is_string() {
        api.options["workspaceId"].clone()
    } else {
        let data = api
            .graphql(
                "query BoardPlainWorkspace { myWorkspace { id } }",
                json!({}),
            )
            .await?;
        data["myWorkspace"]["id"].clone()
    };
    Ok(
        json!({"channel":workspace,"name":null,"thread":thread["id"],"messages":messages,"more":more,"next":more.then_some(&page["endCursor"])}),
    )
}
