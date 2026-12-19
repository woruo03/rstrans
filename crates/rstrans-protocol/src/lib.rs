//! Shared JSON-RPC protocol, configuration, and DTO contracts for `rstrans`.

pub mod config;
pub mod error;
pub mod rpc;
pub mod types;

pub use config::{
    BatchConfig, BrowseConfig, BrowseViewMode, CacheConfig, CircuitBreakerConfig, EditAssistConfig,
    ExtractConfig, GlossaryConfig, HoverConfig, HoverDisplayMode, LanguagesConfig, LogLevel,
    LoggingConfig, MarkdownConfig, MarkdownViewMode, NamingStyle, NetworkConfig, ProviderConfig,
    ProviderType, RateLimitConfig, RuntimeConfig, SidebarConfig,
};
pub use error::{
    ALL_PROVIDERS_RATE_LIMITED, DOCUMENT_NOT_SYNCED, INTERNAL_ERROR, INVALID_CONFIG,
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, PROVIDER_ERROR, ProtocolError,
    REQUEST_CANCELLED,
};
pub use rpc::{
    CancelParams, IncomingMessage, JSONRPC_VERSION, RequestId, RpcError, RpcNotification,
    RpcRequest, RpcResponse, methods,
};
pub use types::{
    CacheStatsResponse, CircuitBreakerStateKind, ConfigUpdateParams, ConfigUpdateResponse,
    DocCloseParams, DocSyncParams, HistoryEntry, HistoryListRequest, HistoryListResponse,
    HoverRequest, HoverResponse, HoverTargetKind, LogNotification, MarkdownBlockPatch,
    MarkdownRenderRequest, MarkdownRenderResponse, PingResponse, Position, ProviderStatus,
    ProviderTestResponse, ProviderTestResult, Range, RenderedComment, RenderedCommentLine,
    ReplaceRequest, ReplaceResponse, StatusNotification, TextTranslateRequest,
    TextTranslateResponse, VarNameCandidate, VarNameRequest, VarNameResponse, ViewportRequest,
    ViewportResponse,
};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn protocol_types_are_send_sync() {
        assert_send_sync::<ProtocolError>();
        assert_send_sync::<RequestId>();
        assert_send_sync::<RpcRequest>();
        assert_send_sync::<RpcResponse>();
        assert_send_sync::<RpcNotification>();
        assert_send_sync::<IncomingMessage>();
        assert_send_sync::<RuntimeConfig>();
        assert_send_sync::<ProviderConfig>();
        assert_send_sync::<HoverRequest>();
        assert_send_sync::<HoverResponse>();
        assert_send_sync::<ViewportRequest>();
        assert_send_sync::<ViewportResponse>();
        assert_send_sync::<ReplaceRequest>();
        assert_send_sync::<ReplaceResponse>();
        assert_send_sync::<VarNameRequest>();
        assert_send_sync::<VarNameResponse>();
        assert_send_sync::<TextTranslateRequest>();
        assert_send_sync::<TextTranslateResponse>();
        assert_send_sync::<MarkdownRenderRequest>();
        assert_send_sync::<MarkdownRenderResponse>();
        assert_send_sync::<CacheStatsResponse>();
        assert_send_sync::<HistoryListRequest>();
        assert_send_sync::<HistoryListResponse>();
        assert_send_sync::<StatusNotification>();
        assert_send_sync::<ProviderTestResponse>();
        assert_send_sync::<LogNotification>();
    }

    #[test]
    fn runtime_config_default_has_single_google2_provider() {
        let cfg = RuntimeConfig::default();
        assert_eq!(cfg.providers.len(), 1);
        assert_eq!(cfg.providers[0].id, "google2");
        assert_eq!(cfg.providers[0].r#type, ProviderType::Google2);
        assert!(cfg.providers[0].enabled);
        assert_eq!(cfg.languages.source, "auto");
        assert_eq!(cfg.languages.target, "zh-CN");
        assert_eq!(cfg.languages.secondary, "en");
        assert_eq!(cfg.edit_assist.var_name_styles.len(), 5);
    }

    #[test]
    fn provider_config_debug_redacts_api_key() {
        let mut cfg = ProviderConfig::default_google2();
        cfg.api_key = Some("sk-super-secret-value".to_owned());
        let formatted = format!("{cfg:?}");
        assert!(!formatted.contains("sk-super-secret-value"));
        assert!(formatted.contains("[REDACTED]"));

        cfg.api_key = None;
        let formatted_none = format!("{cfg:?}");
        assert!(formatted_none.contains("None"));
        assert!(!formatted_none.contains("[REDACTED]"));
    }

    #[test]
    fn naming_style_serde_exact_names() {
        let cases = [
            (NamingStyle::CamelCase, "\"camelCase\""),
            (NamingStyle::PascalCase, "\"PascalCase\""),
            (NamingStyle::SnakeCase, "\"snake_case\""),
            (NamingStyle::ScreamingSnakeCase, "\"SCREAMING_SNAKE_CASE\""),
            (NamingStyle::KebabCase, "\"kebab-case\""),
        ];

        for (style, expected) in cases {
            let encoded = serde_json::to_string(&style).unwrap();
            assert_eq!(encoded, expected);
            let decoded: NamingStyle = serde_json::from_str(expected).unwrap();
            assert_eq!(decoded, style);
        }
    }

    #[test]
    fn rpc_request_and_notification_parse_line() {
        let req_line = r#"{"jsonrpc":"2.0","id":42,"method":"system/ping","params":{}}"#;
        match IncomingMessage::parse_line(req_line).unwrap() {
            IncomingMessage::Request(req) => {
                assert_eq!(req.id, RequestId::Number(42));
                assert_eq!(req.id.to_string(), "42");
                assert_eq!(req.method, methods::SYSTEM_PING);
            }
            IncomingMessage::Notification(_) => panic!("expected request"),
        }

        let str_id_line =
            r#"{"jsonrpc":"2.0","id":"abc","method":"doc/close","params":{"uri":"file:///a.rs"}}"#;
        match IncomingMessage::parse_line(str_id_line).unwrap() {
            IncomingMessage::Request(req) => {
                assert_eq!(req.id, RequestId::String("abc".to_owned()));
                assert_eq!(req.id.to_string(), "abc");
            }
            IncomingMessage::Notification(_) => panic!("expected request"),
        }

        let notif_line = r#"{"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":7}}"#;
        match IncomingMessage::parse_line(notif_line).unwrap() {
            IncomingMessage::Notification(notif) => {
                assert_eq!(notif.method, methods::CANCEL_REQUEST);
                let params: CancelParams = serde_json::from_value(notif.params).unwrap();
                assert_eq!(params.id, RequestId::Number(7));
            }
            IncomingMessage::Request(_) => panic!("expected notification"),
        }

        let bad_version = r#"{"jsonrpc":"1.0","id":1,"method":"system/ping"}"#;
        assert!(matches!(
            IncomingMessage::parse_line(bad_version),
            Err(ProtocolError::InvalidVersion { .. })
        ));
    }

    #[test]
    fn key_types_round_trip_json_camel_case() {
        let cfg_json = json!({
            "providers": [{
                "id": "llm",
                "type": "openaiCompatible",
                "baseUrl": "https://example.com/v1",
                "model": "gpt-4o-mini",
                "apiKeyEnv": "OPENAI_API_KEY"
            }],
            "hover": {
                "enabled": true,
                "contentMode": "appendBelow"
            }
        });
        let cfg: RuntimeConfig = serde_json::from_value(cfg_json).unwrap();
        assert_eq!(cfg.providers[0].r#type, ProviderType::OpenaiCompatible);
        assert!(cfg.providers[0].enabled);
        assert_eq!(cfg.hover.content_mode, HoverDisplayMode::AppendBelow);
        assert!(cfg.hover.translate_comments);

        let reencoded = serde_json::to_string(&cfg).unwrap();
        let decoded: RuntimeConfig = serde_json::from_str(&reencoded).unwrap();
        assert_eq!(decoded, cfg);

        let response = RpcResponse::try_ok(
            RequestId::Number(1),
            &PingResponse {
                version: "0.1.0".to_owned(),
                uptime_secs: 12,
            },
        )
        .unwrap();
        let resp_value = serde_json::to_value(&response).unwrap();
        assert!(resp_value.get("error").is_none());
        assert_eq!(resp_value["result"]["uptimeSecs"], 12);
        let resp_decoded: RpcResponse = serde_json::from_value(resp_value).unwrap();
        assert_eq!(resp_decoded, response);

        let hover_resp = HoverResponse {
            target_kind: HoverTargetKind::StringLiteral,
            range: Some(Range {
                start: Position {
                    line: 1,
                    character: 2,
                },
                end: Position {
                    line: 1,
                    character: 10,
                },
            }),
            original_text: "hello".to_owned(),
            translated_text: "你好".to_owned(),
            display_mode: HoverDisplayMode::Replace,
            provider_id: "google2".to_owned(),
            from_cache: true,
            replacement_text: None,
            skipped: false,
        };
        let encoded_hover = serde_json::to_string(&hover_resp).unwrap();
        assert!(encoded_hover.contains("\"targetKind\":\"stringLiteral\""));
        let decoded_hover: HoverResponse = serde_json::from_str(&encoded_hover).unwrap();
        assert_eq!(decoded_hover, hover_resp);
    }
}
