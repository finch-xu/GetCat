//! GraphQL 请求体的会话状态：schema 加载状态与编辑器补全。
//!
//! schema 只在会话内有效（不落盘）：服务端 schema 随部署变化，缓存旧的反而误导。
//! 补全提供者与 Tab 共享一个 `Rc<RefCell<…>>` 槽，schema 加载完成后写进去，编辑器下一次
//! 触发补全就能用上，不需要重建编辑器。

use std::cell::RefCell;
use std::rc::Rc;

use anyhow::Result;
use getcat_core::graphql::{self, Schema};
use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt};
use gpui_kit::{App, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    Documentation, TextEdit,
};

/// 共享的 schema 槽。
pub type SchemaSlot = Rc<RefCell<Option<Rc<Schema>>>>;

#[derive(Debug, Clone, Default)]
pub enum SchemaStatus {
    #[default]
    Idle,
    Loading,
    Ready {
        types: usize,
    },
    Failed(String),
}

/// 光标处的补全项：替换当前正在输入的字段名前缀。
pub fn completion_items(schema: &Schema, rope: &Rope, offset: usize) -> Vec<CompletionItem> {
    let text = rope.to_string();
    let c = graphql::complete(schema, &text, offset);
    let end = offset.min(text.len());
    let range = lsp_types::Range {
        start: rope.offset_to_position(c.prefix_start),
        end: rope.offset_to_position(end),
    };
    c.items
        .into_iter()
        .map(|item| CompletionItem {
            label: item.name.clone(),
            kind: Some(CompletionItemKind::FIELD),
            detail: Some(item.detail),
            documentation: item.description.map(Documentation::String),
            filter_text: Some(item.name.clone()),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                range,
                new_text: item.name,
            })),
            ..Default::default()
        })
        .collect()
}

pub struct GraphQlCompletions {
    pub schema: SchemaSlot,
}

impl CompletionProvider for GraphQlCompletions {
    fn completions(
        &self,
        rope: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let items = match self.schema.borrow().as_ref() {
            Some(schema) => completion_items(schema, rope, offset),
            None => Vec::new(),
        };
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    /// 输入名字字符、`{` 或空白后都尝试补全；没有 schema 时直接不触发。
    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _: &mut App) -> bool {
        self.schema.borrow().is_some()
            && new_text
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '{')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Schema {
        graphql::schema_from_response(
            br#"{"data":{"__schema":{"queryType":{"name":"Query"},"types":[
                {"kind":"OBJECT","name":"Query","fields":[
                    {"name":"user","args":[],"type":{"kind":"OBJECT","name":"User"}},
                    {"name":"users","args":[],"type":{"kind":"LIST","ofType":{"kind":"OBJECT","name":"User"}}}
                ]},
                {"kind":"OBJECT","name":"User","fields":[
                    {"name":"id","args":[],"type":{"kind":"SCALAR","name":"ID"}}
                ]}
            ]}}}"#,
        )
        .unwrap()
    }

    #[test]
    fn graphql_completion_items_replace_the_prefix() {
        let rope = Rope::from("query {\n  us");
        let items = completion_items(&schema(), &rope, rope.len());
        let labels: Vec<_> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["user", "users"]);
        let Some(CompletionTextEdit::Edit(edit)) = &items[1].text_edit else {
            panic!("text edit")
        };
        assert_eq!(edit.range.start, lsp_types::Position::new(1, 2));
        assert_eq!(edit.range.end, lsp_types::Position::new(1, 4));
        assert_eq!(edit.new_text, "users");
        assert_eq!(items[1].detail.as_deref(), Some("[User]"));
    }
}
