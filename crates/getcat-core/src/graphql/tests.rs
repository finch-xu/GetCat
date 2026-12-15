use serde_json::json;

use super::*;

/// 小型 schema：Query { user(id: ID!): User, users: [User!]! }，User { id, name, friends: [User], posts: [Post] }，
/// Post { title }，Mutation { createUser(name: String!): User }。
fn schema() -> Schema {
    let named = |kind: &str, name: &str| json!({"kind": kind, "name": name, "ofType": null});
    let non_null =
        |inner: serde_json::Value| json!({"kind": "NON_NULL", "name": null, "ofType": inner});
    let list = |inner: serde_json::Value| json!({"kind": "LIST", "name": null, "ofType": inner});
    let field = |name: &str, ty: serde_json::Value| json!({"name": name, "description": null, "args": [], "type": ty});
    let doc = json!({"data": {"__schema": {
        "queryType": {"name": "Query"},
        "mutationType": {"name": "Mutation"},
        "subscriptionType": null,
        "types": [
            {"kind": "OBJECT", "name": "Query", "fields": [
                {"name": "user", "description": "Find a user", "args": [
                    {"name": "id", "type": non_null(named("SCALAR", "ID"))}
                ], "type": named("OBJECT", "User")},
                field("users", non_null(list(non_null(named("OBJECT", "User"))))),
            ]},
            {"kind": "OBJECT", "name": "User", "fields": [
                field("id", non_null(named("SCALAR", "ID"))),
                field("name", named("SCALAR", "String")),
                field("friends", list(named("OBJECT", "User"))),
                field("posts", list(named("OBJECT", "Post"))),
            ]},
            {"kind": "OBJECT", "name": "Post", "fields": [field("title", named("SCALAR", "String"))]},
            {"kind": "OBJECT", "name": "Mutation", "fields": [
                {"name": "createUser", "description": null, "args": [
                    {"name": "name", "type": non_null(named("SCALAR", "String"))}
                ], "type": named("OBJECT", "User")}
            ]},
            {"kind": "SCALAR", "name": "String", "fields": null},
        ]
    }}});
    Schema::from_introspection(&doc).unwrap()
}

fn names(c: &Completion) -> Vec<&str> {
    c.items.iter().map(|i| i.name.as_str()).collect()
}

/// `|` 标出光标位置。
fn at(text: &str) -> Completion {
    let cursor = text.find('|').unwrap();
    let text = text.replace('|', "");
    complete(&schema(), &text, cursor)
}

#[test]
fn schema_parses_introspection() {
    let s = schema();
    assert_eq!(s.query.as_deref(), Some("Query"));
    assert_eq!(s.mutation.as_deref(), Some("Mutation"));
    assert_eq!(s.subscription, None);
    let user = &s.types["Query"].fields[0];
    assert_eq!(user.name, "user");
    assert_eq!(user.type_name, "User");
    assert_eq!(user.display, "User");
    assert_eq!(user.args, vec![("id".to_string(), "ID!".to_string())]);
    assert_eq!(s.types["Query"].fields[1].display, "[User!]!");
    assert_eq!(s.type_count(), 5);
    // 不带 data 包装也认
    let bare = json!({"__schema": {"queryType": {"name": "Q"}, "types": []}});
    assert!(Schema::from_introspection(&bare).is_ok());
    assert!(Schema::from_introspection(&json!({"errors": []})).is_err());
}

#[test]
fn complete_root_fields() {
    assert_eq!(names(&at("{ |")), ["user", "users", "__typename"]);
    let c = at("query Q { us|");
    assert_eq!(names(&c), ["user", "users"]);
    assert_eq!(c.prefix_start, "query Q { ".len());
}

#[test]
fn complete_nested_fields() {
    assert_eq!(names(&at("{ users { friends { po| } }")), ["posts"]);
    assert_eq!(names(&at("{ users { na|")), ["name"]);
    // 别名
    assert_eq!(names(&at("{ u: user(id: 1) { posts { t|")), ["title"]);
    // 内联片段
    assert_eq!(names(&at("{ user(id: 1) { ... on Post { t|")), ["title"]);
    // 片段定义
    assert_eq!(names(&at("fragment F on User { fr|")), ["friends"]);
}

#[test]
fn complete_skips_arguments_and_strings() {
    // 参数括号里（包括输入对象的花括号）不补全，也不打乱层级
    assert!(at("{ user(id: \"{|").items.is_empty());
    assert!(at("{ user(filter: { a|").items.is_empty());
    assert_eq!(names(&at("{ user(filter: { a: \"}\" }) { na|")), ["name"]);
    // 注释与字符串里的花括号不算
    assert_eq!(names(&at("# {\n{ users { \"\"\"}\"\"\" na|")), ["name"]);
    assert!(at("{ users { # na|").items.is_empty());
    // 不认识的字段：不给建议也不崩
    assert!(at("{ nope { x|").items.is_empty());
    // 光标落在多字节字符中间、越界
    let c = complete(&schema(), "{ 名字", 4);
    assert!(c.prefix_start <= 4);
    let _ = complete(&schema(), "{ u", 999);
    // 多余的右括号
    let _ = at("}}} { |");
}

#[test]
fn complete_mutation_root() {
    assert_eq!(names(&at("mutation { cr|")), ["createUser"]);
    assert!(at("subscription { |").items.is_empty());
}

#[test]
fn schema_from_response_reports_non_json() {
    assert!(matches!(
        schema_from_response(b"<html>"),
        Err(SchemaError::NotJson(_))
    ));
    let s = schema_from_response(br#"{"data":{"__schema":{"queryType":{"name":"Q"},"types":[]}}}"#)
        .unwrap();
    assert_eq!(s.query.as_deref(), Some("Q"));
    assert_eq!(
        schema_from_response(br#"{"errors":[{"message":"introspection disabled"}]}"#),
        Err(SchemaError::Errors("introspection disabled".into()))
    );
}

#[test]
fn extract_operations_handles_named_anonymous_and_fragments() {
    let doc = r#"
        # comment with subscription fake { x }
        fragment UserFields on User { id name }
        query GetUser($id: ID!) { user(id: $id) { ...UserFields } }
        mutation UpdateUser { updateUser { id } }
        subscription OnMessage { messageAdded { text } }
    "#;
    let ops = extract_operations(doc);
    assert_eq!(
        ops,
        vec![
            GraphQlOperation {
                kind: GraphQlOpKind::Query,
                name: Some("GetUser".into()),
            },
            GraphQlOperation {
                kind: GraphQlOpKind::Mutation,
                name: Some("UpdateUser".into()),
            },
            GraphQlOperation {
                kind: GraphQlOpKind::Subscription,
                name: Some("OnMessage".into()),
            },
        ]
    );
    assert_eq!(
        active_operation_kind(doc, "OnMessage"),
        GraphQlOpKind::Subscription
    );
    assert_eq!(active_operation_kind(doc, ""), GraphQlOpKind::Query);
    assert_eq!(
        extract_operations("{ viewer { id } }"),
        vec![GraphQlOperation {
            kind: GraphQlOpKind::Query,
            name: None
        }]
    );
}
