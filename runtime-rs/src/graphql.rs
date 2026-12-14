use serde_json::{json, Value};

pub const QUERY_FIELDS: &[&str] = &[
    "health",
    "localWorkspace",
    "strategyLibrary",
    "previewStrategyImport",
    "strategyHome",
    "strategyDetail",
    "strategyInstrumentContext",
    "strategyVersionHistory",
    "strategyBuilder",
    "instrumentScreen",
    "sessionSchedule",
    "strategyContractMetadata",
    "strategyResearchWorkspace",
    "strategyExecutionWorkspace",
    "runCenter",
    "robustnessRuns",
    "robustnessRun",
    "robustnessReport",
    "researchRollup",
    "alertCenter",
    "discoverWorkspace",
    "strategyShareWorkspace",
    "pluginsProviders",
    "entitlements",
    "adminPluginManifestRegistry",
    "connectWorkspace",
];

pub const MUTATION_FIELDS: &[&str] = &[
    "createInstrumentScreen",
    "prepareSessionSchedule",
    "noop",
    "storeCredentials",
    "testCredentials",
    "installPluginManifest",
    "installPluginPackage",
    "createPluginInstance",
    "configurePluginInstance",
    "enablePluginInstance",
    "disablePluginInstance",
    "upgradePluginInstance",
    "rollbackPluginInstance",
    "removePluginInstance",
    "storePluginCredentials",
    "revokePluginCredentials",
    "refreshPluginHealth",
    "revokeSightlineSelection",
    "denyEntitlementOverride",
    "revokeEntitlementOverride",
    "createStrategy",
    "createStrategyAiDraft",
    "saveBuilderDraft",
    "selectStrategySemanticNode",
    "proposeStrategyPatch",
    "reviewStrategyPatch",
    "applyStrategyPatch",
    "validateBuilderDraft",
    "validateStrategyExpression",
    "publishStrategy",
    "duplicateStrategy",
    "archiveStrategy",
    "restoreStrategy",
    "compileStrategyPreview",
    "runStrategyResearch",
    "runScenarioValuation",
    "runPortfolioRisk",
    "portfolioRiskReport",
    "fillQualityInspect",
    "fillQualityReport",
    "fillQualityReplay",
    "fillQualityExport",
    "attributionJournalReview",
    "attributionJournalReport",
    "attributionJournalInspect",
    "attributionJournalReplay",
    "attributionJournalExport",
    "createResearchDataset",
    "queueStrategyResearchJob",
    "strategyResearchJobStatus",
    "promoteStrategyResearchToPaper",
    "saveExecutionConfig",
    "controlManagedPosition",
    "previewManagedPositionReassignment",
    "activationReadiness",
    "activateExecution",
    "deactivateStrategyExecution",
    "updateProviderInstance",
    "enableProviderInstance",
    "disableProviderInstance",
    "acknowledgeAlert",
    "createStrategyShareSnapshot",
    "revokeStrategyShareSnapshot",
    "runBacktest",
    "createRobustnessRun",
    "processRobustnessRun",
    "cancelRobustnessRun",
    "retryRobustnessRun",
    "replayRobustnessRun",
    "exportRobustnessRun",
    "backtestReportExport",
    "runResearchSweep",
    "createResearchUniverse",
    "runStrategyOnce",
    "schedulerStart",
    "schedulerRun",
    "schedulerStop",
    "reconcileOrders",
];

fn field_descriptors(names: &[&str]) -> Vec<Value> {
    names
        .iter()
        .map(|name| {
            json!({
                "name": name,
                "description": Value::Null,
                "args": [],
                "type": { "kind": "SCALAR", "name": "JSON", "ofType": Value::Null },
                "isDeprecated": false,
                "deprecationReason": Value::Null,
            })
        })
        .collect()
}

fn object_type(name: &str, fields: &[&str]) -> Value {
    json!({
        "kind": "OBJECT",
        "name": name,
        "description": Value::Null,
        "fields": field_descriptors(fields),
        "inputFields": Value::Null,
        "interfaces": [],
        "enumValues": Value::Null,
        "possibleTypes": Value::Null,
    })
}

pub async fn execute(request: Value) -> Value {
    let query = request
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut data = serde_json::Map::new();
    if query.contains("__schema") {
        let query_type = object_type("Query", QUERY_FIELDS);
        let mutation_type = object_type("Mutation", MUTATION_FIELDS);
        data.insert(
            "__schema".to_string(),
            json!({
                "queryType": query_type,
                "mutationType": mutation_type,
                "subscriptionType": Value::Null,
                "types": [
                    object_type("Query", QUERY_FIELDS),
                    object_type("Mutation", MUTATION_FIELDS),
                ],
                "directives": [],
            }),
        );
    }
    if query.contains("__type") {
        let type_name = request
            .get("variables")
            .and_then(|v| v.get("name"))
            .and_then(Value::as_str)
            .or_else(|| {
                if query.contains("\"Mutation\"") {
                    Some("Mutation")
                } else {
                    Some("Query")
                }
            })
            .unwrap_or("Query");
        let type_value = match type_name {
            "Query" => object_type("Query", QUERY_FIELDS),
            "Mutation" => object_type("Mutation", MUTATION_FIELDS),
            _ => Value::Null,
        };
        data.insert("__type".to_string(), type_value);
    }
    if data.is_empty() {
        return json!({
            "errors": [{"message": "unsupported introspection query"}]
        });
    }
    json!({ "data": data })
}

pub fn is_standard_introspection(request: &Value) -> bool {
    if request.get("operationName").and_then(Value::as_str) == Some("__schema") {
        return false;
    }
    let query = request
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default();
    query.contains("__schema") || query.contains("__type")
}
