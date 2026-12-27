use board_access::{block, blocks, blocks_in, check_definition, check_value, find_blocks, handle};
use board_core::{Request, Result, State};
use serde_json::{Value, json};

fn register(s: &mut State, body: Value) -> Result<Value> {
    handle(s, &Request::new("POST", "/schemas").with_body(body))
}
fn version(name: &str, v: u32) -> Value {
    json!({"name":name,"version":v,"schema":{"type":"object"}})
}
fn ids(s: &mut State) -> Vec<String> {
    handle(s, &Request::new("GET", "/schemas")).unwrap()["schemas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn versions_are_immutable_and_ordered_numerically() {
    let s = &mut State::default();
    for (name, v) in [("zoo", 1), ("ace", 21), ("ace", 3)] {
        let body = version(name, v);
        let first = register(s, body.clone()).unwrap();
        let repeat = register(s, body.clone()).unwrap();
        assert_eq!(first["created"], true);
        assert_eq!(repeat["created"], false);
        assert_eq!(repeat["schema"], first["schema"]);
        let mut edit = body;
        edit["description"] = json!("changed");
        assert_eq!(register(s, edit).unwrap_err().code, "schema_immutable");
    }
    assert_eq!(
        ids(s),
        [
            "git-commit@1",
            "vercel-deployment@1",
            "ace@3",
            "ace@21",
            "zoo@1"
        ]
    );
    assert_eq!(
        register(s, version("git-commit", 2)).unwrap_err().code,
        "reserved_schema"
    );
    let mut extra = version("board", 1);
    extra["notes"] = json!("an unknown field");
    assert_eq!(register(s, extra).unwrap_err().code, "invalid_request");
}

#[test]
fn name_version_description_and_count_boundaries() {
    let s = &mut State::default();
    for (n, v) in [("UP", 1), ("2a", 1), ("a/b", 2), ("a", 0), ("a", 100000)] {
        assert_eq!(
            register(s, version(n, v)).unwrap_err().code,
            "invalid_request"
        );
    }
    let mut item = version(&"a".repeat(80), 99999);
    item["description"] = json!("a".repeat(2001));
    assert_eq!(
        register(s, item.clone()).unwrap_err().code,
        "invalid_request"
    );
    item["description"] = json!("a".repeat(2000));
    register(s, item.clone()).unwrap();
    for i in 1..500 {
        register(s, version("sample", i)).unwrap();
    }
    assert_eq!(ids(s).len(), 502);
    assert_eq!(
        register(s, version("sample", 500)).unwrap_err().code,
        "too_many_schemas"
    );
    assert_eq!(register(s, item).unwrap()["created"], false);
}

#[test]
fn definitions_reject_unknown_rules_but_allow_literal_keys() {
    for bad in [
        json!({"type":"number"}),
        json!({"type":"object","$ref":"#/a"}),
        json!({"type":"object","properties":{"a":{"pattern":"."}}}),
        json!({"type":"object","properties":{"tags":{"type":"array","uniqueItems":true}}}),
        json!({"type":"object","properties":{"tags":{"type":["string","string"]}}}),
        json!({"type":"object","required":["a","a"]}),
        json!({"type":"object","oneOf":[]}),
        json!({"type":"object","enum":[{"a":"\0"}]}),
        json!({"type":"object","title":"x".repeat(33000)}),
        json!({"type":"object","enum":vec![1;600]}),
    ] {
        assert!(check_definition(&bad).is_err(), "{bad}");
    }
    check_definition(&json!({"type":"object","properties":{"pattern":{"enum":[{"$ref":"literal"}]},"properties":{"const":{"pattern":"x"}}}})).unwrap();
    let mut wide = json!({"type":"object","properties":{}});
    for n in 0..63 {
        wide["properties"][format!("field{n}")] = json!({"type":"number"});
    }
    check_definition(&wide).unwrap();
    wide["properties"]["overflow"] = json!({});
    assert!(check_definition(&wide).unwrap_err().contains("64"));
    let mut nested = json!({"type":"object"});
    for _ in 0..7 {
        nested = json!({"type":"object","properties":{"x":nested}});
    }
    check_definition(&nested).unwrap();
    assert!(
        check_definition(&json!({"type":"object","properties":{"x":nested}}))
            .unwrap_err()
            .contains("16")
    );
}

#[test]
fn json_errors_locate_the_offending_field() {
    let schema = json!({"type":"object","required":["id","action"],"additionalProperties":false,
    "properties":{"id":{"type":"string"},"action":{"enum":["start","stop"]},"config":{"type":"object","properties":{
        "vcpus":{"type":"integer"},"tags":{"type":"array","items":{"type":"string","maxLength":3}}
    }}}});
    for (item, message) in [
        (json!([]), "it must be an object"),
        (json!({"action":"start"}), "id is missing"),
        (
            json!({"id":"1","action":"boot"}),
            r#"action must be "start" or "stop""#,
        ),
        (
            json!({"id":"1","action":"start","extra":1}),
            "extra isn't one of its fields",
        ),
        (
            json!({"id":"1","action":"start","config":{"vcpus":1.5}}),
            "config.vcpus must be an integer",
        ),
        (
            json!({"id":"1","action":"start","config":{"tags":["😀😀😀","abcd"]}}),
            "config.tags[1] must be at most 3 characters",
        ),
    ] {
        assert_eq!(check_value(&schema, &item).unwrap_err(), message);
    }
}

#[test]
fn json_errors_keep_board_keyword_and_instance_order() {
    let schema = json!({
        "not": {},
        "properties": {"config": {"properties": {"a/b~": {"type": ["string", "integer", "null"]}}}},
        "additionalProperties": false,
        "required": ["z", "config"],
        "type": "object"
    });
    for (item, message) in [
        (json!([]), "it must be an object"),
        (json!({"extra": 1}), "z is missing"),
        (
            json!({"extra": 1, "config": {"a/b~": false}, "z": 0}),
            "extra isn't one of its fields",
        ),
        (
            json!({"config": {"a/b~": false}, "extra": 1, "z": 0}),
            "config.a/b~ must be a string or an integer or null",
        ),
    ] {
        assert_eq!(check_value(&schema, &item).unwrap_err(), message);
    }
    let schema = json!({
        "allOf": [{"properties": {"second": false}}, {"properties": {"first": false}}],
        "not": {}
    });
    assert_eq!(
        check_value(&schema, &json!({"first": 1, "second": 2})).unwrap_err(),
        "second isn't allowed"
    );
    let schema = json!({"additionalProperties": {"items": {"maxLength": 2.0}}});
    assert_eq!(
        check_value(&schema, &json!({"z": ["ok", "long"], "a": ["long"]})).unwrap_err(),
        "z[1] must be at most 2.0 characters"
    );
}

#[test]
fn fractional_multiples_use_decimal_semantics() {
    let schema = json!({"type": "object", "properties": {"n": {"multipleOf": 0.1}}});
    check_definition(&schema).unwrap();
    for n in [0.3, -0.3, 0.0] {
        check_value(&schema, &json!({"n": n})).unwrap();
    }
    for n in [0.31, 0.30000000000000004] {
        assert_eq!(
            check_value(&schema, &json!({"n": n})).unwrap_err(),
            "n must be a multiple of 0.1"
        );
    }
}

#[test]
fn schema_annotations_do_not_change_the_draft_or_literal_data() {
    let schema = json!({
        "$schema": "https://example.invalid/schema",
        "type": "object",
        "properties": {
            "n": {"$schema": "http://json-schema.org/draft-04/schema#", "exclusiveMinimum": 0},
            "literal": {"const": {"$schema": "literal"}}
        }
    });
    check_definition(&schema).unwrap();
    check_value(&schema, &json!({"n": 1, "literal": {"$schema": "literal"}})).unwrap();
    assert_eq!(
        check_value(&schema, &json!({"n": 0})).unwrap_err(),
        "n must be above 0"
    );
    assert!(check_value(&schema, &json!({"n": 1, "literal": {}})).is_err());
    assert!(check_value(&json!({"$ref": "file:///example.json"}), &json!({})).is_err());
}

#[test]
fn fixed_values_and_union_semantics() {
    let literal = json!({"type":"object","properties":{"v":{"enum":[{"a":1,"b":[1,2]},"x",null,2]},"w":{"const":{"k":[true,{"n":null}]}}}});
    check_value(
        &literal,
        &json!({"v":{"b":[1,2],"a":1},"w":{"k":[true,{"n":null}]}}),
    )
    .unwrap();
    for value in [
        json!({"v":"2"}),
        json!({"w":{"k":[true,{}]}}),
        json!({"v":{"a":1,"b":[2,1]}}),
    ] {
        assert!(check_value(&literal, &value).is_err());
    }
    let small = json!({"type":"integer","maximum":10});
    let even = json!({"type":"integer","multipleOf":2});
    for (rule, expected) in [
        (json!({"allOf":[small,even]}), [true, false, false, false]),
        (json!({"anyOf":[small,even]}), [true, true, true, false]),
        (json!({"oneOf":[small,even]}), [false, true, true, false]),
        (json!({"not":even}), [false, true, false, true]),
    ] {
        assert_eq!(
            [4, 5, 12, 13].map(|n| check_value(&rule, &json!(n)).is_ok()),
            expected
        );
    }
}

#[test]
fn union_errors_keep_branch_order_and_match_count() {
    let schema = json!({"properties": {"choice": {"anyOf": [
        {"allOf": [{"properties": {"z": false}}, {"properties": {"a": false}}]},
        {"const": 0, "type": ["integer", "string"]}
    ]}}});
    assert_eq!(
        check_value(&schema, &json!({"choice": {"a": 1, "z": 2}})).unwrap_err(),
        "choice matches none of the 2 it can be: choice.z isn't allowed; choice must be an integer or a string"
    );
    assert_eq!(
        check_value(&json!({"oneOf": [true, false, true, true]}), &json!(0)).unwrap_err(),
        "it matches 3 of the 4 it can be, and must match one"
    );
}

#[test]
fn string_formats() {
    for (format, a, b, x, y) in [
        ("date", "2024-02-29", "2026-11-10", "2026-02-29", "26-11-10"),
        (
            "time",
            "10:20:30",
            "10:20:30.5+02:00",
            "24:00:00Z",
            "10:20Z",
        ),
        (
            "date-time",
            "2026-11-10T10:20:30Z",
            "2026-11-10T10:20:30.123-03:00",
            "2026-11-10",
            "2026-02-30T10:20:30Z",
        ),
        (
            "email",
            "ada@acme.com",
            "ada.l+board@mail.acme.com",
            "ada@acme",
            "a b@acme.com",
        ),
        (
            "uri",
            "https://example.org/x?y=1#z",
            "mailto:ada@acme.com",
            "/relative",
            "https://exa mple.com",
        ),
        (
            "uuid",
            "123e4567-e89b-12d3-a456-426614174000",
            "123E4567-E89B-12D3-A456-426614174000",
            "123e4567e89b12d3a456426614174000",
            "not-a-uuid",
        ),
        ("hostname", "example.org", "a-b.c", "-a.com", "exa_mple.com"),
        ("ipv4", "1.2.3.4", "255.255.255.255", "256.1.1.1", "1.2.3"),
        ("ipv6", "::1", "::ffff:1.2.3.4", "1::2::3", "1:2:3:4:5:6:7"),
    ] {
        let schema = json!({"format":format});
        assert_eq!(
            [a, b, x, y].map(|v| check_value(&schema, &json!(v)).is_ok()),
            [true, true, false, false],
            "{format}"
        );
        check_value(&schema, &json!(7)).unwrap();
    }
}

#[test]
fn board_specific_formats_keep_their_edge_cases() {
    for (format, good, bad) in [
        ("time", "10:20:30+02", "23:60:00"),
        ("date-time", "2026-11-10 10:20:30", "2026-11-10T10:20"),
        ("email", "a!b@board.example", r#""a b"@board.example"#),
        ("uri", "board:[opaque]", "board:%xy"),
        (
            "uuid",
            "URN:UUID:123e4567-e89b-12d3-a456-426614174000",
            "urn:UUID:123e4567-e89b-12d3-a456-426614174000",
        ),
        ("hostname", "example.org.", "example.org.."),
        ("ipv4", "001.002.003.004", "0001.2.3.4"),
    ] {
        let schema = json!({"format": format});
        check_value(&schema, &json!(good)).unwrap();
        assert!(check_value(&schema, &json!(bad)).is_err(), "{format}");
    }
}

#[test]
fn markdown_examples_do_not_create_records() {
    let record = "~~~json#a@1\n{}\n~~~";
    let shown = "  ~~~json#a@1\n  {}\n  ~~~";
    for prefix in ["- shown", "- shown\nmore text", "- shown\n"] {
        assert!(find_blocks(&format!("{prefix}\n{shown}")).is_empty());
    }
    for example in [
        "- ~~~json#a@1\n  {}",
        "1. ~~~json#a@1\n   {}\n   ~~~",
        "> ~~~json#a@1\n> {}",
        "    ~~~json#a@1\n    {}\n    ~~~",
        "~~~~markdown\n~~~json#a@1\n{}\n~~~\n~~~~",
        "~~~json\n{}\n~~~",
        "inline ~~~json#a@1",
    ] {
        let text = format!("{example}\n{record}");
        assert_eq!(
            blocks_in(&text),
            [json!({"schema":"a","version":1,"data":{}})],
            "{text}"
        );
    }
}

#[test]
fn block_source_offsets_use_utf16_and_roundtrip_arbitrary_data() {
    let ticks = "```";
    let data = json!({"text":format!("note\n{ticks}\n{ticks}json#other@1\n{{}}\n{ticks}"),"emoji":"😀","array":[1,null,{"x":"y"}]});
    let record = block("sample@2", &data).unwrap();
    let text = format!("😀\n{record}\nafter");
    let found = find_blocks(&text);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["data"], data);
    assert_eq!(found[0]["start"], 3);
    assert_eq!(found[0]["end"], 3 + record.encode_utf16().count());
    assert_eq!(find_blocks(&text.replace('\n', "\r\n"))[0]["data"], data);
    assert!(block("Sample", &data).is_err());
}

#[test]
fn fenced_records_keep_raw_source_and_utf16_boundaries() {
    let prefix = "😀\r\n";
    let first = "   ~~~~json#a@1 extra\r\n  {\"emoji\":\"😀\"}\r\n  ~~~~~ \t";
    let gap = "\r\n👋\r\n";
    let last = "```json#b@2\r\n{}\r\n```";
    let text = format!("{prefix}{first}{gap}{last}\r\n");
    let found = find_blocks(&text);
    assert_eq!(found.len(), 2);
    let start = prefix.encode_utf16().count();
    let end = start + first.encode_utf16().count();
    assert_eq!(found[0]["start"], start);
    assert_eq!(found[0]["end"], end);
    assert_eq!(found[0]["source"], "  {\"emoji\":\"😀\"}\r");
    assert_eq!(found[0]["data"], json!({"emoji":"😀"}));
    let start = end + gap.encode_utf16().count();
    assert_eq!(found[1]["start"], start);
    assert_eq!(found[1]["end"], start + last.encode_utf16().count());
    assert_eq!(found[1]["source"], "{}\r");
}

#[test]
fn invalid_fences_report_their_own_problem_and_abort_writes() {
    let s = State::default();
    for (text, problem) in [
        ("~~~json#a@1\n{ id: x }\n~~~", "the a@1 block isn't JSON"),
        ("~~~json#a@1\n[]\n~~~", "the a@1 block isn't a JSON object"),
        ("~~~json#a@1\n~~~", "the a@1 block isn't JSON"),
        (
            "~~~~json#a@1\n{}\n~~~",
            "the a@1 block's fence never closes",
        ),
        (
            "~~~json#a@1\n{}\n~~~ not a close",
            "the a@1 block's fence never closes",
        ),
        (
            "~~~json#A\n{}\n~~~",
            "A names no schema: one is name@version, like sandbox@1",
        ),
    ] {
        let found = find_blocks(text);
        assert_eq!(found[0]["problem"], problem);
        assert_eq!(blocks(&s, text).unwrap_err().message, problem);
        assert!(blocks_in(text).is_empty());
    }
    let good = block("git-commit@1", &json!({"sha":"a".repeat(40),"title":"ok"})).unwrap();
    let bad = block(
        "git-commit@1",
        &json!({"sha":"A".repeat(40),"title":"oops"}),
    )
    .unwrap();
    assert_eq!(blocks(&s, &good).unwrap().len(), 1);
    let deployment = |url| block("vercel-deployment@1", &json!({"url": url})).unwrap();
    assert_eq!(
        blocks(&s, &deployment("https://example.org/"))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        blocks(&s, &deployment("http://example.org/"))
            .unwrap_err()
            .message,
        "the vercel-deployment@1 block doesn't match its schema: url must match ^https://"
    );
    assert_eq!(
        blocks(&s, &format!("{good}\n{bad}")).unwrap_err().code,
        "invalid_block"
    );
    assert_eq!(
        blocks(&s, "~~~json#unknown@1\n{}\n~~~").unwrap_err().code,
        "schema_not_found"
    );
}
