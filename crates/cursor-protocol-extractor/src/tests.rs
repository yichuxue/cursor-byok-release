//! Ports of the upstream Go extractor tests that local loop still needs.

use std::collections::HashMap;

use super::{
    BundleScan, Enum, ExtractError, Field, FieldKind, FieldNumber, FieldType, MapValue, Message,
    NamedFieldKind, Service, Strictness, SymbolKind, TypeContext, TypeToken, ValueKind,
    declaration_coverage, extract_from_sources, has_placeholder, merge_messages_by_type_name,
    parse_field_object_source, reclassify_enum_fields, resolver_from_scan, scan_source,
    validate_required_shapes,
};

fn field_by_name<'a>(fields: &'a [Field], name: &str) -> Option<&'a Field> {
    fields.iter().find(|field| field.name == name)
}

/// A compact-syntax bundle declaring the `RunInference` mode-config shapes.
const RUN_INFERENCE_BUNDLE: &str = r#"
D6t="aiserver.v1.";
class F6t extends Base{static $p(){return D6t}}
K6t=(0,s.QT)(r.proto3,D6t,"InferenceMessageRole",[[0,"UNSPECIFIED"],[1,"USER"],[2,"ASSISTANT"],[3,"TOOL"],[4,"SYSTEM"]],1);
class z7t extends F6t{
  static $(){return["RunInferenceClientMessage|1 run_request #0 message|4 finish_run #1 message",Qp1,lf1]}
}
class vf1 extends F6t{
  static $(){return["RunInferencePromptModelMetadata|1 vendor 9|36 feature_flags 9,#0|46 agent_mode_configs #1*|48 ask_question_config #2?",Tf1,Cf1,wf1]}
}
class Cf1 extends F6t{
  static $(){return["RunInferenceAgentModeConfig|1 mode_id 9|2 enable_ask_question_tool 8|3 switch_mode_tool_config #0?",kf1]}
}
class wf1 extends F6t{
  static $(){return["RunInferenceAskQuestionConfig|1 tool_name 9|2 auto_reject_first 8"]}
}
class Tf1 extends F6t{
  static $(){return["RunInferenceFlagValue|1 bool_value 8 value|2 number_value 1 value|3 string_value 9 value"]}
}
class kf1 extends F6t{
  static $(){return["RunInferenceSwitchModeToolConfig|1 target_modes 9*"]}
}
class Lp1 extends F6t{
  static $(){return["InferenceToolResultPart|1 tool_call_id 9|3 result #0",r.Value]}
}
class hf1 extends F6t{
  static $(){return["RunInferenceRunReady|12 metric_labels 9,9|4 prompt_model_metadata #0",vf1]}
}
InferenceReason=enumType(proto3,__protoPackage117,"InferenceReason",[[0,"UNSPECIFIED"],[1,"GEMINI_VIDEO_SUBAGENT"]],1);
__protoPackage117="aiserver.v1.";
var Pf1={typeName:"aiserver.v1.InferenceService",methods:{runInference:{name:"RunInference",I:z7t,O:hf1,kind:ye.BiDiStreaming},runInferenceSSE:{name:"RunInferenceSSE",I:j$e,O:hf1,kind:ye.ServerStreaming},recordEmpty:{name:"RecordEmpty",I:z7t,O:r.Empty,kind:ye.Unary}}};
"#;

fn enum_by_name<'a>(enums: &'a [Enum], type_name: &str) -> Option<&'a Enum> {
    enums.iter().find(|item| item.type_name == type_name)
}

#[test]
fn parse_field_object_supports_shorthand_type() {
    let field = parse_field_object_source(
        r#"{no:4,name:"file_not_found",kind:"message",T,oneof:"result"}"#,
    )
    .expect("parse shorthand T");
    assert_eq!(field.type_token, Some(TypeToken::Named("T".into())));
    assert_eq!(
        field.field_type(),
        FieldType::Named {
            kind: NamedFieldKind::Message,
            name: Some("T".into()),
        }
    );
}

#[test]
fn a_scalar_field_carries_no_map_parts_even_when_the_object_lists_them() {
    let field =
        parse_field_object_source(r#"{no:1,name:"n",kind:"scalar",T:5,K:9,V:{kind:"message"}}"#)
            .expect("parse");

    assert_eq!(field.field_type(), FieldType::Scalar { width: Some(5) });
}

#[test]
fn a_map_field_binds_its_key_and_value_to_the_map_shape() {
    let field = parse_field_object_source(
        r#"{no:1,name:"labels",kind:"map",K:9,V:{kind:"message",T:Row}}"#,
    )
    .expect("parse");

    assert_eq!(
        field.field_type(),
        FieldType::Map {
            key: Some(9),
            value: MapValue::Named {
                kind: NamedFieldKind::Message,
                name: Some("Row".into()),
            },
        }
    );
}

#[test]
fn webpack_export_alias_resolves_service_message_type() {
    const BUNDLE: &str = r#"
1:(e,t,n)=>{
  n.d(t,{KS:()=>T,_B:()=>r});
  var r;
  class T {}
  T.typeName="agent.v1.AgentClientMessage";
  n.proto3.util.setEnumType(r,"agent.v1.DiagnosticSeverity",[]);
},
2:(e,t,n)=>{
  var r=n(1);
  const service={typeName:"agent.v1.AgentService",methods:{run:{name:"Run",I:r.KS,O:r.KS,kind:n.MethodKind.BiDiStreaming}}};
}
"#;
    let scan = scan_source(BUNDLE);
    let resolver = resolver_from_scan(&scan);
    let service = scan
        .services
        .iter()
        .find(|service| service.type_name == "agent.v1.AgentService")
        .expect("AgentService");
    let type_name = resolver
        .resolve_type_name(
            "r.KS",
            TypeContext::new("agent.v1", scan.source_end(), service.module_start),
            SymbolKind::Message,
        )
        .or_else(|| {
            resolver.resolve_type_name(
                "r.KS",
                TypeContext::new("agent.v1", u32::MAX, service.module_start),
                SymbolKind::Message,
            )
        });
    assert_eq!(type_name.as_deref(), Some("agent.v1.AgentClientMessage"));
}

#[test]
fn resolver_prefers_expected_kind_over_current_package() {
    let resolver = super::TypeResolver::new(
        &[Message {
            type_name: "git_forge.v1.GetTagResponse".into(),
            var_name: "nt".into(),
            internal_name: String::new(),
            fields: Vec::new(),
            package: "git_forge.v1".into(),
            short_name: "GetTagResponse".into(),
            pos: 10,
            module_start: Some(1),
        }],
        &[Enum {
            type_name: "origin.v1.TeamGroupKind".into(),
            var_name: "nt".into(),
            values: Vec::new(),
            package: "origin.v1".into(),
            short_name: "TeamGroupKind".into(),
            pos: 20,
            module_start: Some(1),
        }],
        &HashMap::default(),
        &HashMap::default(),
        HashMap::default(),
    );
    let type_name = resolver
        .resolve_type_name(
            "nt",
            TypeContext::new("origin.v1", 30, Some(1)),
            SymbolKind::Message,
        )
        .expect("cross-package message");
    assert_eq!(type_name, "git_forge.v1.GetTagResponse");
}

#[test]
fn modern_factory_syntax_extracts_in_app_ad_service_types() {
    const BUNDLE: &str = r#"
42:(e,t,n)=>{
  var HasSeenAdRequest=n.makeMessageType("aiserver.v1.HasSeenAdRequest",()=>[{no:1,name:"ad_id",kind:"scalar",T:9}]),
      HasSeenAdResponse=n.makeMessageType("aiserver.v1.HasSeenAdResponse",()=>[{no:1,name:"has_seen",kind:"scalar",T:8}]),
      MarkAdAsSeenResponse=n.makeMessageType("aiserver.v1.MarkAdAsSeenResponse",[]),
      Placement=n.makeEnum("aiserver.v1.InAppAdPlacement",[{no:0,name:"IN_APP_AD_PLACEMENT_UNSPECIFIED",localName:"UNSPECIFIED"}]),
      InAppAdService={typeName:"aiserver.v1.InAppAdService",methods:{hasSeenAd:{name:"HasSeenAd",I:HasSeenAdRequest,O:HasSeenAdResponse,kind:n.MethodKind.Unary},markAdAsSeen:{name:"MarkAdAsSeen",I:HasSeenAdRequest,O:MarkAdAsSeenResponse,kind:n.MethodKind.Unary}}};
}
"#;
    let scan = scan_source(BUNDLE);
    assert_eq!(
        scan.messages.len(),
        3,
        "messages: {:?}",
        scan.messages
            .iter()
            .map(|m| (m.type_name.clone(), m.var_name.clone()))
            .collect::<Vec<_>>()
    );
    assert_eq!(scan.messages[0].fields[0].name, "ad_id");
    assert_eq!(scan.enums.len(), 1);
    assert_eq!(scan.enums[0].type_name, "aiserver.v1.InAppAdPlacement");
    assert_eq!(scan.services.len(), 1);
    assert_eq!(scan.services[0].methods.len(), 2);
    let resolver = resolver_from_scan(&scan);
    let method = &scan.services[0].methods[0];
    let service = &scan.services[0];
    let context = TypeContext::new(&service.package, service.pos, service.module_start);
    let input = resolver
        .resolve_type_name(&method.input_type, context, SymbolKind::Message)
        .expect("input");
    let output = resolver
        .resolve_type_name(&method.output_type, context, SymbolKind::Message)
        .expect("output");
    assert_eq!(input, "aiserver.v1.HasSeenAdRequest");
    assert_eq!(output, "aiserver.v1.HasSeenAdResponse");
}

#[test]
fn resolver_maps_dotted_google_well_known_types() {
    let resolver = super::TypeResolver::new(
        &[],
        &[],
        &HashMap::default(),
        &HashMap::default(),
        HashMap::default(),
    );
    assert_eq!(
        resolver
            .resolve_type_name(
                "r.Empty",
                TypeContext::new("aiserver.v1", 0, None),
                SymbolKind::Message
            )
            .as_deref(),
        Some("google.protobuf.Empty")
    );
    assert_eq!(
        resolver
            .resolve_type_name(
                "r.Value",
                TypeContext::new("aiserver.v1", 0, None),
                SymbolKind::Message
            )
            .as_deref(),
        Some("google.protobuf.Value")
    );
}

#[test]
fn assignment_alias_resolves_standard_protobuf_type() {
    const BUNDLE: &str = r#"
1:(e,t,n)=>{
  var Timestamp=class TimestampMessage extends Base{};
  Timestamp.typeName="google.protobuf.Timestamp",Timestamp.fields=n.proto3.util.newFieldList(()=>[]),ua=Timestamp;
  var Request=n.makeMessageType("aiserver.v1.Request",()=>[{no:1,name:"created_at",kind:"message",T:ua}]);
}
"#;
    let scan = scan_source(BUNDLE);
    let resolver = resolver_from_scan(&scan);
    let type_name = resolver
        .resolve_type_name(
            "ua",
            TypeContext::new(
                "aiserver.v1",
                u32::MAX,
                scan.messages
                    .last()
                    .and_then(|message| message.module_start),
            ),
            SymbolKind::Message,
        )
        .expect("alias");
    assert_eq!(type_name, "google.protobuf.Timestamp");
}

#[test]
fn declaration_coverage_reports_unparsed_types_and_ignores_google_types() {
    const BUNDLE: &str = r#"
var Request=n.makeMessageType("aiserver.v1.Request",()=>[]);
var Missing=n.makeMessageType("aiserver.v1.Missing",()=>[]);
var Timestamp=n.makeMessageType("google.protobuf.Timestamp",()=>[]);
var Service={typeName:"aiserver.v1.TestService",methods:{}};
"#;
    let scan = scan_source(BUNDLE);
    let messages = vec![Message {
        type_name: "aiserver.v1.Request".into(),
        var_name: String::new(),
        internal_name: String::new(),
        fields: Vec::new(),
        package: "aiserver.v1".into(),
        short_name: "Request".into(),
        pos: 0,
        module_start: None,
    }];
    let services = vec![Service {
        type_name: "aiserver.v1.TestService".into(),
        var_name: String::new(),
        methods: Vec::new(),
        package: "aiserver.v1".into(),
        short_name: "TestService".into(),
        pos: 0,
        module_start: None,
    }];
    let coverage = declaration_coverage(&scan.declared, &messages, &[], &services);
    assert_eq!((coverage.declared, coverage.extracted), (3, 2));
    assert_eq!(coverage.missing, vec!["aiserver.v1.Missing".to_string()]);
}

#[test]
fn extract_services_supports_anonymous_descriptors() {
    const BUNDLE: &str = r#"services.push({typeName:"aiserver.v1.FileSyncService",methods:{sync:{name:"Sync",I:Request,O:Response,kind:n.MethodKind.Unary}}})"#;
    let scan = scan_source(BUNDLE);
    assert_eq!(scan.services.len(), 1);
    assert_eq!(scan.services[0].type_name, "aiserver.v1.FileSyncService");
    assert_eq!(scan.services[0].methods[0].name, "Sync");
}

#[test]
fn blob_metadata_type_name_is_not_a_proto_declaration() {
    const BUNDLE: &str = r#"
getBlobMetadataCallback({blobType:{kind:"proto",typeName:"agent.v1.RedactedConversationStateStructure"}});
var Keep=n.makeMessageType("agent.v1.Keep",()=>[]);
"#;
    let scan = scan_source(BUNDLE);
    assert!(
        !scan
            .declared
            .iter()
            .any(|name| name == "agent.v1.RedactedConversationStateStructure")
    );
    assert!(scan.declared.iter().any(|name| name == "agent.v1.Keep"));
}

#[test]
fn real_unknown_prefixed_field_names_are_not_placeholders() {
    let nothing_declared = |_: &str| false;
    assert!(!has_placeholder(
        "  string unknown_tool_error_template = 1;",
        nothing_declared
    ));
    assert!(has_placeholder("  string unknown = 1;", nothing_declared));
    assert!(has_placeholder("  bytes field_12 = 12;", nothing_declared));
    // A oneof case can legitimately be called `unknown`; the placeholder
    // signature only counts while its type is undeclared in the file.
    assert!(has_placeholder("  Unknown unknown = 10;", nothing_declared));
    assert!(!has_placeholder("  Unknown unknown = 10;", |name| name == "Unknown"));
}

#[test]
fn module_syntax_inside_a_bundle_keeps_its_declarations() {
    // Cursor embeds ESM chunks in an otherwise CommonJS bundle. Read as CJS,
    // the `import` is a parse error and its chunk loses declarations; the
    // module reading must win.
    const BUNDLE: &str = r#"
import { useState } from 'react';
var Keep=n.makeMessageType("agent.v1.Keep",()=>[{no:1,name:"id",kind:"scalar",T:9}]);
"#;
    let scan = scan_source(BUNDLE);
    assert_eq!(scan.diagnostics.parse_error_count(), 0);
    assert!(
        scan.messages
            .iter()
            .any(|message| message.type_name == "agent.v1.Keep")
    );
}

#[test]
fn new_field_list_outside_a_message_class_is_not_a_schema() {
    // protobuf's own runtime builds a field list from a runtime field object;
    // that array is not a message's field schema and must not be reported as a
    // skipped field.
    const BUNDLE: &str = r"
function dQd(e,t){let r;return{typeName:t,get field(){return e.util.newFieldList([s]).list()[0]},runtime:e}}
";
    let scan = scan_source(BUNDLE);
    assert_eq!(scan.diagnostics.skipped_field_objects, 0);
    assert!(
        scan.messages.is_empty(),
        "a field list outside a message is not a schema"
    );
}

#[test]
fn compact_map_values_may_reference_another_declaration() {
    const BUNDLE: &str = r#"
P="agent.v1.";
class Base{static $p(){return P}}
class A extends Base{static $(){return["Holder|1 items 9,#0",B]}}
class B extends Base{static $(){return["Item|1 id 9"]}}
"#;
    let scan = scan_source(BUNDLE);
    assert!(
        scan.diagnostics.unrecognized_inputs.is_empty(),
        "{:?}",
        scan.diagnostics.unrecognized_inputs
    );
    let holder = scan
        .messages
        .iter()
        .find(|message| message.type_name == "agent.v1.Holder")
        .expect("holder");
    let items = field_by_name(&holder.fields, "items").expect("items");
    assert_eq!(items.map_value_kind, ValueKind::Message);
    assert_eq!(
        items.map_value_t,
        Some(TypeToken::Named("agent.v1.Item".into()))
    );
}

#[test]
fn compact_refs_without_a_schema_entry_are_reported() {
    const BUNDLE: &str = r#"
P="agent.v1.";
class Base{static $p(){return P}}
class A extends Base{static $(){return["Holder|1 items 9,#3"]}}
"#;
    let scan = scan_source(BUNDLE);
    assert!(
        scan.diagnostics
            .unrecognized_inputs
            .iter()
            .any(|item| item.contains("`#3`")),
        "{:?}",
        scan.diagnostics.unrecognized_inputs
    );
}

#[test]
fn compact_enum_value_names_are_decoded_before_prefixing() {
    // The name is split with a JS line continuation inside its string literal;
    // that continuation is not part of the name, and `CC` is one acronym.
    let values = crate::compact::extract_compact_enum_values(
        "[[0,\"AGENT_HOST_C\\\nC_PLUGIN_SOURCE_TYPE_UNSPECIFIED\"],[1,\"AGENT_HOST_CC_PLUGIN_SOURCE_TYPE_URL\"]]",
        "AgentHostCCPluginSourceType",
    );
    assert_eq!(
        values[0].name,
        "AGENT_HOST_CC_PLUGIN_SOURCE_TYPE_UNSPECIFIED"
    );
    assert_eq!(values[1].name, "AGENT_HOST_CC_PLUGIN_SOURCE_TYPE_URL");
}

#[test]
fn merge_messages_prefers_primary_bundle_and_keeps_supplemental_types() {
    let merged = merge_messages_by_type_name(vec![
        Message {
            type_name: "aiserver.v1.Shared".into(),
            var_name: String::new(),
            internal_name: String::new(),
            fields: vec![Field::new(
                FieldNumber::try_from(1).unwrap(),
                "primary",
                FieldKind::Scalar,
            )],
            package: "aiserver.v1".into(),
            short_name: "Shared".into(),
            pos: 0,
            module_start: None,
        },
        Message {
            type_name: "aiserver.v1.Shared".into(),
            var_name: String::new(),
            internal_name: String::new(),
            fields: vec![Field::new(
                FieldNumber::try_from(1).unwrap(),
                "supplemental",
                FieldKind::Scalar,
            )],
            package: "aiserver.v1".into(),
            short_name: "Shared".into(),
            pos: 0,
            module_start: None,
        },
        Message {
            type_name: "aiserver.v1.LegacyOnly".into(),
            var_name: String::new(),
            internal_name: String::new(),
            fields: Vec::new(),
            package: "aiserver.v1".into(),
            short_name: "LegacyOnly".into(),
            pos: 0,
            module_start: None,
        },
    ]);
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].fields.len(), 1);
    assert_eq!(merged[1].type_name, "aiserver.v1.LegacyOnly");
}

#[test]
fn merge_messages_prefers_qualified_type_references() {
    let unresolved = Message {
        type_name: "aiserver.v1.BuiltinToolResult".into(),
        var_name: String::new(),
        internal_name: String::new(),
        fields: vec![Field {
            type_token: Some(TypeToken::Named("uR".into())),
            oneof: Some("result".into()),
            ..Field::new(
                FieldNumber::try_from(5).unwrap(),
                "edit_result",
                FieldKind::Message,
            )
        }],
        package: "aiserver.v1".into(),
        short_name: "BuiltinToolResult".into(),
        pos: 0,
        module_start: None,
    };
    let qualified = Message {
        type_name: "aiserver.v1.BuiltinToolResult".into(),
        var_name: String::new(),
        internal_name: String::new(),
        fields: vec![Field {
            type_token: Some(TypeToken::Named("aiserver.v1.EditResult".into())),
            oneof: Some("result".into()),
            ..Field::new(
                FieldNumber::try_from(5).unwrap(),
                "edit_result",
                FieldKind::Message,
            )
        }],
        package: "aiserver.v1".into(),
        short_name: "BuiltinToolResult".into(),
        pos: 0,
        module_start: None,
    };
    let merged = merge_messages_by_type_name(vec![unresolved, qualified]);
    assert_eq!(
        merged[0].fields[0].type_token,
        Some(TypeToken::Named("aiserver.v1.EditResult".into()))
    );
}

#[test]
fn merge_messages_prefers_more_complete_definition() {
    let subset = Message {
        type_name: "aiserver.v1.RunInferencePromptModelMetadata".into(),
        var_name: String::new(),
        internal_name: String::new(),
        fields: vec![Field::new(
            FieldNumber::try_from(1).unwrap(),
            "vendor",
            FieldKind::Scalar,
        )],
        package: "aiserver.v1".into(),
        short_name: "RunInferencePromptModelMetadata".into(),
        pos: 0,
        module_start: None,
    };
    let complete = Message {
        type_name: "aiserver.v1.RunInferencePromptModelMetadata".into(),
        var_name: String::new(),
        internal_name: String::new(),
        fields: vec![
            Field::new(
                FieldNumber::try_from(1).unwrap(),
                "vendor",
                FieldKind::Scalar,
            ),
            Field {
                type_token: Some(TypeToken::Named(
                    "aiserver.v1.RunInferenceAgentModeConfig".into(),
                )),
                repeated: true,
                ..Field::new(
                    FieldNumber::try_from(46).unwrap(),
                    "agent_mode_configs",
                    FieldKind::Message,
                )
            },
            Field {
                type_token: Some(TypeToken::Named(
                    "aiserver.v1.RunInferenceAskQuestionConfig".into(),
                )),
                optional: true,
                ..Field::new(
                    FieldNumber::try_from(48).unwrap(),
                    "ask_question_config",
                    FieldKind::Message,
                )
            },
        ],
        package: "aiserver.v1".into(),
        short_name: "RunInferencePromptModelMetadata".into(),
        pos: 0,
        module_start: None,
    };
    let merged = merge_messages_by_type_name(vec![subset, complete]);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].fields.len(), 3);
}

#[test]
fn compact_factory_extracts_run_inference_mode_config() {
    let mut scan = scan_run_inference_bundle();
    let by_type = messages_by_type(&scan);
    assert_run_inference_metadata(&by_type);
    assert_run_inference_maps(&by_type);
    let role = enum_by_name(&scan.enums, "aiserver.v1.InferenceMessageRole").expect("role");
    assert_eq!(role.values.len(), 5);
    assert_eq!(role.values[1].name, "INFERENCE_MESSAGE_ROLE_USER");
    let reason = enum_by_name(&scan.enums, "aiserver.v1.InferenceReason").expect("reason");
    assert_eq!(
        reason.values[1].name,
        "INFERENCE_REASON_GEMINI_VIDEO_SUBAGENT"
    );
    assert_eq!(scan.services.len(), 1);
    assert_eq!(scan.services[0].type_name, "aiserver.v1.InferenceService");
    let resolver = resolver_from_scan(&scan);
    super::normalize_type_references(&mut scan.messages, &mut scan.services, &resolver);
    assert_eq!(
        scan.services[0].methods[2].output_type,
        "google.protobuf.Empty"
    );
}

fn scan_run_inference_bundle() -> BundleScan {
    let mut scan = scan_source(RUN_INFERENCE_BUNDLE);
    reclassify_enum_fields(&mut scan.messages, &scan.enums);
    scan
}

fn messages_by_type(scan: &BundleScan) -> HashMap<String, Message> {
    scan.messages
        .iter()
        .map(|message| (message.type_name.clone(), message.clone()))
        .collect()
}

fn assert_run_inference_metadata(by_type: &HashMap<String, Message>) {
    let meta = by_type
        .get("aiserver.v1.RunInferencePromptModelMetadata")
        .expect("metadata");
    let field = field_by_name(&meta.fields, "agent_mode_configs").expect("agent_mode_configs");
    assert!(field.repeated);
    assert_eq!(
        field.type_token,
        Some(TypeToken::Named(
            "aiserver.v1.RunInferenceAgentModeConfig".into()
        ))
    );
    let ask = field_by_name(&meta.fields, "ask_question_config").expect("ask_question_config");
    assert!(ask.optional);
    assert_eq!(
        ask.type_token,
        Some(TypeToken::Named(
            "aiserver.v1.RunInferenceAskQuestionConfig".into()
        ))
    );
    let mode = by_type
        .get("aiserver.v1.RunInferenceAgentModeConfig")
        .expect("mode config");
    assert!(field_by_name(&mode.fields, "mode_id").is_some());
    assert!(field_by_name(&mode.fields, "enable_ask_question_tool").is_some());
}

fn assert_run_inference_maps(by_type: &HashMap<String, Message>) {
    let result_part = by_type
        .get("aiserver.v1.InferenceToolResultPart")
        .expect("result part");
    let result = field_by_name(&result_part.fields, "result").expect("result");
    assert_eq!(
        result.type_token,
        Some(TypeToken::Named("google.protobuf.Value".into()))
    );
    let ready = by_type
        .get("aiserver.v1.RunInferenceRunReady")
        .expect("run ready");
    let labels = field_by_name(&ready.fields, "metric_labels").expect("metric_labels");
    assert_eq!(labels.kind, FieldKind::Map);
    assert_eq!(labels.map_key, Some(9));
    assert_eq!(labels.map_value_kind, ValueKind::Scalar);
}

#[test]
fn validate_required_shapes_accepts_run_inference_mode_config() {
    const BODY: &str = r"
message RunInferenceAgentModeConfig {
  string mode_id = 1;
  bool enable_ask_question_tool = 2;
  optional RunInferenceSwitchModeToolConfig switch_mode_tool_config = 3;
}
message RunInferencePromptModelMetadata {
  repeated RunInferenceAgentModeConfig agent_mode_configs = 46;
  optional RunInferenceAskQuestionConfig ask_question_config = 48;
}
service InferenceService {
  rpc RunInference(stream RunInferenceClientMessage) returns (stream RunInferenceServerMessage) {}
  rpc RunInferenceSSE(BidiRequestId) returns (stream RunInferenceServerMessage) {}
}
";
    validate_required_shapes("aiserver_v1.proto", "aiserver.v1", BODY).expect("valid shapes");
}

#[test]
fn validate_required_shapes_stays_inside_message_block() {
    const BODY: &str = r"
message RunInferencePromptModelMetadata {
  string vendor = 1;
}
message Other {
  repeated RunInferenceAgentModeConfig agent_mode_configs = 46;
  optional RunInferenceAskQuestionConfig ask_question_config = 48;
}
";
    let err = validate_required_shapes("aiserver_v1.proto", "aiserver.v1", BODY)
        .expect_err("cross-message leak");
    assert!(err.to_string().contains("agent_mode_configs"), "got {err}");
}

#[test]
fn validate_required_shapes_rejects_a_missing_message() {
    const BODY: &str = r"
message RunInferenceAgentModeConfig {
  string mode_id = 1;
  bool enable_ask_question_tool = 2;
  optional RunInferenceSwitchModeToolConfig switch_mode_tool_config = 3;
}
service InferenceService {
  rpc RunInference(stream RunInferenceClientMessage) returns (stream RunInferenceServerMessage) {}
  rpc RunInferenceSSE(BidiRequestId) returns (stream RunInferenceServerMessage) {}
}
";
    let err = validate_required_shapes("aiserver_v1.proto", "aiserver.v1", BODY)
        .expect_err("missing metadata");
    assert!(
        err.to_string().contains("RunInferencePromptModelMetadata"),
        "got {err}"
    );
}

#[test]
fn validate_required_shapes_rejects_a_missing_service() {
    const BODY: &str = r"
message RunInferenceAgentModeConfig {
  string mode_id = 1;
  bool enable_ask_question_tool = 2;
  optional RunInferenceSwitchModeToolConfig switch_mode_tool_config = 3;
}
message RunInferencePromptModelMetadata {
  repeated RunInferenceAgentModeConfig agent_mode_configs = 46;
  optional RunInferenceAskQuestionConfig ask_question_config = 48;
}
";
    let err = validate_required_shapes("aiserver_v1.proto", "aiserver.v1", BODY)
        .expect_err("missing service");
    assert!(err.to_string().contains("InferenceService"), "got {err}");
}

#[test]
fn validate_required_shapes_rejects_agent_package_without_stream_shapes() {
    let err = validate_required_shapes("agent_v1.proto", "agent.v1", "syntax = \"proto3\";\n")
        .expect_err("empty agent package");
    assert!(err.to_string().contains("agent_v1.proto"), "got {err}");
}

#[test]
fn strict_extract_rejects_a_bundle_with_no_declarations() {
    const BUNDLE: &str = "// a valid JS file without any protobuf declarations\nvar unused = 1;\n";
    let err = extract_from_sources(&[BUNDLE.to_string()], Strictness::Strict)
        .expect_err("empty extraction must not pass strict");
    assert!(err.to_string().contains("shape"), "got {err}");
}

#[test]
fn lenient_extract_keeps_files_for_a_bundle_with_no_declarations() {
    const BUNDLE: &str = "// a valid JS file without any protobuf declarations\nvar unused = 1;\n";
    let result = extract_from_sources(&[BUNDLE.to_string()], Strictness::Lenient).expect("lenient");
    assert!(result.files.contains_key("agent_v1.proto"));
    assert!(
        !result.diagnostics.shape_errors.is_empty(),
        "a bundle with no declarations must report the shapes it could not find"
    );
}

#[test]
fn strict_extract_rejects_invalid_field_numbers() {
    const BUNDLE: &str = r#"
var Keep=n.makeMessageType("aiserver.v1.Keep",()=>[{no:0,name:"zero",kind:"scalar",T:9}]);
var Ads={typeName:"aiserver.v1.InAppAdService",methods:{ping:{name:"Ping",I:Keep,O:Keep,kind:n.MethodKind.Unary}}};
"#;
    let result = extract_from_sources(&[BUNDLE.to_string()], Strictness::Lenient).expect("lenient");
    assert!(
        result.diagnostics.skipped_field_objects >= 1,
        "a `no: 0` field must be skipped"
    );
    let strict = extract_from_sources(&[BUNDLE.to_string()], Strictness::Strict);
    assert!(strict.is_err(), "a skipped field must fail strict");
}

#[test]
fn field_number_rejects_zero_missing_and_reserved_tags() {
    assert!(FieldNumber::try_from(0).is_err());
    assert!(FieldNumber::try_from(-1).is_err());
    assert!(FieldNumber::try_from(19_000).is_err());
    assert!(FieldNumber::try_from(19_999).is_err());
    assert!(FieldNumber::try_from(536_870_912).is_err());
    assert_eq!(FieldNumber::try_from(1).unwrap().get(), 1);
    assert_eq!(
        FieldNumber::try_from(536_870_911).unwrap().get(),
        536_870_911
    );
    assert_eq!(FieldNumber::try_from(20_000).unwrap().get(), 20_000);
}

#[test]
fn strict_extract_rejects_unknown_bundle_kind() {
    const BUNDLE: &str = r#"
var Keep=n.makeMessageType("aiserver.v1.Keep",()=>[{no:1,name:"id",kind:"not_a_kind",T:9}]);
var Ads={typeName:"aiserver.v1.InAppAdService",methods:{ping:{name:"Ping",I:Keep,O:Keep,kind:n.MethodKind.Unary}}};
"#;
    let lenient =
        extract_from_sources(&[BUNDLE.to_string()], Strictness::Lenient).expect("lenient");
    assert!(
        !lenient.diagnostics.unrecognized_inputs.is_empty(),
        "unknown kind must be reported"
    );
    let strict = extract_from_sources(&[BUNDLE.to_string()], Strictness::Strict);
    assert!(strict.is_err(), "an unknown kind must fail strict");
}

#[test]
fn strict_extract_rejects_a_method_missing_its_output() {
    const BUNDLE: &str = r#"
var Keep=n.makeMessageType("aiserver.v1.Keep",()=>[{no:1,name:"id",kind:"scalar",T:9}]);
var Ads={typeName:"aiserver.v1.InAppAdService",methods:{ok:{name:"Ok",I:Keep,O:Keep,kind:n.MethodKind.Unary},broken:{name:"Broken",I:Keep}}};
"#;
    let lenient =
        extract_from_sources(&[BUNDLE.to_string()], Strictness::Lenient).expect("lenient");
    assert!(
        lenient
            .diagnostics
            .unrecognized_inputs
            .iter()
            .any(|item| item.contains("Broken")),
        "the broken method must be reported: {:?}",
        lenient.diagnostics.unrecognized_inputs
    );
    let strict = extract_from_sources(&[BUNDLE.to_string()], Strictness::Strict);
    assert!(strict.is_err(), "a broken method must fail strict");
}

#[test]
fn scan_records_oxc_parse_errors() {
    let scan = scan_source("var x = {;");
    assert!(scan.diagnostics.parse_error_count() > 0);
}

#[test]
fn scan_keeps_valid_factory_after_recoverable_noise() {
    let scan = scan_source("var Keep=n.makeMessageType(\"agent.v1.Keep\",()=>[]);");
    assert!(
        scan.messages
            .iter()
            .any(|message| message.type_name == "agent.v1.Keep")
    );
}

#[test]
fn no_strict_extract_keeps_files_when_required_shapes_are_missing() {
    const BUNDLE: &str = r#"
var Keep=n.makeMessageType("aiserver.v1.Keep",()=>[{no:1,name:"id",kind:"scalar",T:9}]);
var Ads={typeName:"aiserver.v1.InAppAdService",methods:{ping:{name:"Ping",I:Keep,O:Keep,kind:n.MethodKind.Unary}}};
"#;
    let result = extract_from_sources(&[BUNDLE.to_string()], Strictness::Lenient).expect("extract");
    assert!(result.files.contains_key("aiserver_v1.proto"));
    assert!(
        !result.diagnostics.shape_errors.is_empty(),
        "the missing local-loop shapes must still be reported"
    );
}

#[test]
fn write_protos_replaces_the_previous_directory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = dir.path().join("out");
    std::fs::create_dir_all(&output).expect("create output");
    std::fs::write(output.join("stale.proto"), "old").expect("stale");
    let mut files = std::collections::HashMap::new();
    files.insert("agent_v1.proto".into(), "syntax = \"proto3\";\n".into());
    let warnings = super::write_protos(&output, &files).expect("write");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(output.join("agent_v1.proto").exists());
    assert!(!output.join("stale.proto").exists());
}

#[test]
fn write_protos_leaves_no_staged_directory_behind() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = dir.path().join("out");
    std::fs::create_dir_all(&output).expect("create output");
    std::fs::write(output.join("stale.proto"), "old").expect("stale");
    let mut files = std::collections::HashMap::new();
    files.insert("agent_v1.proto".into(), "syntax = \"proto3\";\n".into());

    super::write_protos(&output, &files).expect("write");

    let names: Vec<String> = std::fs::read_dir(dir.path())
        .expect("readdir")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into())
        .collect();
    assert_eq!(
        names,
        vec!["out".to_string()],
        "neither temp nor backup remains"
    );
}

#[test]
fn a_failed_publish_keeps_the_previous_contents_in_place() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = dir.path().join("out");
    std::fs::create_dir_all(&output).expect("create output");
    std::fs::write(output.join("stale.proto"), "old").expect("stale");
    // A file name with a path separator cannot be written into the staged
    // directory, so the publish fails before the swap.
    let mut files = std::collections::HashMap::new();
    files.insert("nested/agent_v1.proto".into(), "syntax".into());

    let error = super::write_protos(&output, &files).expect_err("publish fails");

    assert!(matches!(error, ExtractError::Publish { .. }), "{error:?}");
    assert!(
        output.join("stale.proto").exists(),
        "a failed publish must not drop the previous contents"
    );
    assert!(
        !std::fs::read_dir(dir.path())
            .expect("readdir")
            .filter_map(std::result::Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().contains(".tmp.")),
        "the staged directory was cleaned up"
    );
}

#[test]
fn local_loop_extract_drops_unrelated_packages() {
    const BUNDLE: &str = r#"
var Keep=n.makeMessageType("agent.v1.Keep",()=>[{no:1,name:"id",kind:"scalar",T:9}]);
var Drop=n.makeMessageType("origin.v1.Drop",()=>[{no:1,name:"id",kind:"scalar",T:9}]);
var Ads={typeName:"aiserver.v1.InAppAdService",methods:{ping:{name:"Ping",I:Keep,O:Keep,kind:n.MethodKind.Unary}}};
"#;
    let result = extract_from_sources(&[BUNDLE.to_string()], Strictness::Lenient).expect("extract");
    assert!(
        result
            .messages
            .iter()
            .any(|message| message.type_name == "agent.v1.Keep")
    );
    // Other packages stay in the index as copy sources for local-loop types,
    // but no file of theirs is rendered.
    assert!(result.files.contains_key("agent_v1.proto"));
    assert!(result.files.contains_key("aiserver_v1.proto"));
    assert!(!result.files.keys().any(|name| name.contains("origin")));
    for body in result.files.values() {
        assert!(
            !body.contains("origin.v1.Drop"),
            "origin leaked into a file"
        );
    }
}

impl super::BundleScan {
    fn source_end(&self) -> u32 {
        self.messages
            .iter()
            .map(|message| message.pos)
            .chain(self.services.iter().map(|service| service.pos))
            .max()
            .unwrap_or(0)
    }
}
