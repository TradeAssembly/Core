// Native authored paper observations and pure sizing proposal, not broker data.
fn install_execution_package(s:&crate::service::TradeAssemblyService,root:&std::path::Path,calculator:bool)->InstalledPluginPackage{
 install_execution_package_with_health(s,root,calculator,false)
}
fn install_execution_package_with_health(s:&crate::service::TradeAssemblyService,root:&std::path::Path,calculator:bool,health:bool)->InstalledPluginPackage{
 install_execution_package_with_modes(s,root,calculator,health,false)
}
fn install_execution_package_with_modes(s:&crate::service::TradeAssemblyService,root:&std::path::Path,calculator:bool,health:bool,research:bool)->InstalledPluginPackage{
 assert!(!research||calculator,"research applies only to the pure calculator");
 let modes=if research{vec!["paper","backtest"]}else{vec!["paper"]};
 assert!(!health||!calculator,"only explicit math facts package declares health");
 use crate::adapters::plugin_packages::data_package_tests::{archive_files,materials};
 use tradeassembly_plugin_sdk::{execution_snapshot as obs,execution_calculation as calc};
 let (mut descriptor,_,_,_)=materials();let id=if calculator{"fixture.execution.calculation"}else{"fixture.execution.facts"};
 let template=crate::data_pipeline::tests::fixture().0.nodes.into_iter().find_map(|n|n.selected).unwrap();
 let mut schema_docs=vec![(obs::ACCOUNT_SCHEMA,obs::account_schema()),(obs::METADATA_SCHEMA,obs::metadata_schema()),(obs::QUOTE_SCHEMA,obs::quote_schema()),("schema://tradeassembly/execution-decimal@1",obs::decimal_schema()),(calc::INPUT_SCHEMA,calc::input_schema()),(calc::OUTPUT_SCHEMA,calc::output_schema())];
 if health{
  schema_docs.push(("schema://fixture/account-health-request@1",json!({"type":"object","additionalProperties":false,"properties":{}})));
  schema_docs.push(("schema://fixture/account-health-response@1",json!({"type":"object","required":["account"],"properties":{"account":{"type":"object"}}})));
 }
 let doc=|name:&str|{let (_,v)=schema_docs.iter().find(|(id,_)|*id==name).unwrap();json!({"schema":{"schemaRef":name,"sha256":canonical_sha256(v).unwrap()},"shape":"scalar","time":{"intervalMs":null,"completedOnly":true}})};
 let mut operations=vec![];
 for (opid,schema) in if calculator{vec![("plan_calculate",calc::OUTPUT_SCHEMA)]}else{vec![("execution_account",obs::ACCOUNT_SCHEMA),("execution_metadata",obs::METADATA_SCHEMA),("execution_quote",obs::QUOTE_SCHEMA)]}{
  let mut op=serde_json::to_value(&template.operation).unwrap();op["id"]=json!(opid);op["capability"]=json!(format!("test.execution.{opid}@1"));op["protocol"]=json!("stdio");op["apfActionId"]=json!("calculation.read");op["financeResourceType"]=json!("plugin_operation");op["dependencies"]=json!([]);op["credentialGrantRequired"]=json!(false);op["accountBindingRequired"]=json!(!calculator);
  op["traits"]=json!({"modes":modes,"instrumentFamilies":["equity"],"inputSchemaRefs":if calculator{vec![calc::INPUT_SCHEMA,obs::ACCOUNT_SCHEMA,obs::METADATA_SCHEMA,obs::QUOTE_SCHEMA,"schema://tradeassembly/execution-decimal@1"]}else{vec![]},"outputSchemaRefs":[schema],"deterministic":calculator,"replayable":calculator});operations.push(op);
 }
 if health{
  let mut op=operations[0].clone();op["id"]=json!("account.health");op["capability"]=json!("account.health");op["purpose"]=json!("account_health");op["effect"]=json!("read");op["apfActionId"]=json!("broker.order.observe");op["financeResourceType"]=json!("broker_account");op["credentialGrantRequired"]=json!(true);op["accountBindingRequired"]=json!(true);
  op["traits"]=json!({"modes":["paper"],"instrumentFamilies":["equity"],"inputSchemaRefs":["schema://fixture/account-health-request@1"],"outputSchemaRefs":["schema://fixture/account-health-response@1"],"deterministic":false,"replayable":false});operations.push(op);
 }
 let inputs=if calculator{json!({"account":{"data":doc(obs::ACCOUNT_SCHEMA),"required":true,"dependencyId":"account"},"metadata":{"data":doc(obs::METADATA_SCHEMA),"required":true,"dependencyId":"metadata"},"quote":{"data":doc(obs::QUOTE_SCHEMA),"required":true,"dependencyId":"quote"},"availableCash":{"data":doc("schema://tradeassembly/execution-decimal@1"),"required":true,"dependencyId":"available_cash"}})}else{json!({})};
 let opid=if calculator{"plan_calculate"}else{"execution_account"};
 let contract=json!({"schemaVersion":"tradeassembly.operation_data.v2","operationId":opid,"semanticsVersion":"fixture.execution.v1","inputs":inputs,"outputs":if calculator{json!({"proposal":doc(calc::OUTPUT_SCHEMA)})}else{json!({"account":doc(obs::ACCOUNT_SCHEMA)})},"parameterSchema":if calculator{json!({"type":"object","additionalProperties":false,"required":["quantity"],"properties":{"quantity":obs::decimal_schema()}})}else{json!({"type":"object","additionalProperties":false})},"applicability":{"assetClasses":["equity"],"instrumentFamilies":["equity"],"modes":modes},"readiness":"all_required_inputs","warmup":{"minimumObservations":1,"observationsParameter":null,"additionalObservations":0},"state":null});
 let manifest=json!({"metadata":{"id":id,"version":"1","provider":{"id":id,"name":"Authored execution fixture"}},"capabilities":operations.iter().map(|v|json!({"id":v["capability"]})).collect::<Vec<_>>(),"operations":operations,"permissions":[],"configuration":{"fields":[]},"health":{"requiredConfiguration":[],"requiredCredentials":[]}});
 let mb=serde_json::to_vec(&manifest).unwrap();let cb=serde_json::to_vec(&contract).unwrap();let binary=fixture_executable();
 descriptor["package"]["plugin"]["id"]=json!(id);descriptor["package"]["manifest"]["sha256"]=json!(sha256(&mb));descriptor["package"]["targets"][0]["binary"]["sha256"]=json!(sha256(binary));descriptor["dataContracts"]=json!([{"operationId":opid,"document":{"path":"contract.json","sha256":sha256(&cb)},"canonicalSha256":canonical_sha256(&contract).unwrap()}]);descriptor["dataSchemas"]=json!([]);descriptor["package"]["responseSchemas"]=json!([]);
 let mut files=vec![("manifest.json".to_string(),mb),("contract.json".into(),cb),("bin/plugin".into(),binary.to_vec())];
 for (index,(id,schema)) in schema_docs.into_iter().enumerate(){let bytes=serde_json::to_vec(&schema).unwrap();let path=format!("schema-{index}.json");let record=json!({"schemaRef":id,"document":{"path":path,"sha256":sha256(&bytes)},"canonicalSha256":canonical_sha256(&schema).unwrap()});descriptor["dataSchemas"].as_array_mut().unwrap().push(record.clone());let mut response=record;response.as_object_mut().unwrap().remove("canonicalSha256");descriptor["package"]["responseSchemas"].as_array_mut().unwrap().push(response);files.push((path,bytes));}
 files.push(("tradeassembly-plugin.json".into(),serde_json::to_vec(&descriptor).unwrap()));
 let archive=archive_files(files.iter().map(|(n,b)|(n.as_str(),b.clone())).collect());let path=root.join(format!("{id}.tgz"));fs::write(&path,&archive).unwrap();let package=s.runtime().plugin_packages.install(&PluginPackageInstallRequest{source_type:"file".into(),locator:path.to_string_lossy().into(),package_sha256:sha256(&archive),manifest_sha256:canonical_sha256(&manifest).unwrap(),offline:true}).unwrap();
 s.runtime().plugins.install_manifest(id,json!({"pluginRef":id,"manifest":manifest,"manifestDigest":package.manifest_sha256,"package":{"packageSha256":package.package_sha256},"trust":{"level":"test"}}),&ctx("execution-package")).unwrap();
 let mut instance=json!({"instanceRef":id,"pluginRef":id,"providerRef":id,"accountRef":if calculator{Value::Null}else{json!("account://fixture.execution.facts/fixture.paper.provider")},"enabled":true,"activePackageSha256":package.package_sha256,"configuration":{}});
 if health{
  use std::os::unix::fs::PermissionsExt;
  let store=root.join("facts-health");fs::create_dir(&store).unwrap();fs::set_permissions(&store,fs::Permissions::from_mode(0o700)).unwrap();fs::write(store.join("SYNTHETIC_BROKER_ONLY"),b"synthetic only\n").unwrap();
  instance["configuration"]=json!({"fixtureStore":store,"mode":"paper"});
 }
 if !calculator{instance["credentialRef"]=json!("authored-execution-fixture-handle");s.runtime().credentials.store("authored-execution-fixture-handle",&BTreeMap::from([("api_key".into(),"fake-execution-key-no-access".into()),("api_secret".into(),"fake-execution-secret-no-access".into())])).unwrap();}
 if !calculator {instance["accountMode"]=json!("paper");instance["credentialRevision"]=json!(1);instance["credentialStatus"]=json!({"configured":true});instance["health"]=json!({"state":"ready","checkedAtMs":s.runtime().clock.now_ms(),"connectivityChecked":true,"evidenceCurrent":true,"account":{"id":"fixture.paper.provider","mode":"paper","status":"ACTIVE","tradingBlocked":false,"accountBlocked":false,"tradeSuspendedByUser":false}});instance["health"]["binding"]=crate::live_execution_checks::live_health_evidence_binding(&instance);}
 s.runtime().plugins.put_instance(id,instance,&ctx("execution-instance")).unwrap();package
}

#[test]
fn native_paper_plan_and_reservation_are_idempotent_and_owner_scoped(){native_execution_plan_fixture(None)}
fn native_execution_plan_fixture(v2_case:Option<&str>){
 let _evidence_case=NativeExecutionEvidenceCase::enter(v2_case.unwrap_or("planning"));
 use crate::service::{order_plans as plans,data_collections as collections};
 use tradeassembly_plugin_sdk::execution_snapshot as obs;
 let forward=Arc::new(ForwardNative::default());let (mut dir,base,_,_)=data_plans::tests::fixture_service(Some(forward.clone()));
 if v2_case.is_some_and(|c|c.starts_with("financial_screen_auto")||c.starts_with("financial_screen_managed_plan")){dir.disable_cleanup(true);eprintln!("retained automatic fixture root {}",dir.path().display());}
 let automatic_health=v2_case==Some("financial_screen_auto_health");let automatic_stream=matches!(v2_case,Some(AUTOMATIC_STREAM_CASE|STREAM_REBUILD_VALIDATION_CASE|STREAM_WARMUP_VALIDATION_CASE|STREAM_C5_PROFILE_CASE));
 let provisional=v2_case.is_some_and(|c|c.starts_with("financial_screen_managed_plan_provisional"));
 let managed_plan=v2_case.is_some_and(|c|c.starts_with("financial_screen_managed_plan"));let minute_math=v2_case==Some(MANAGED_MINUTE_MATH_CASE);let actual_math=v2_case.is_some_and(actual_managed_math_case);let signal_interval=if minute_math{60000}else if actual_math{86400000}else if automatic_stream{1000}else if managed_plan{1}else{60000};
 let automatic=v2_case.is_some_and(|c|c.starts_with("financial_screen_auto"));let managed=matches!(v2_case,Some("financial_screen_auto_managed"|"financial_screen_auto_worker"));let background=v2_case==Some("financial_screen_auto_worker");
 let dynamic=v2_case.is_some_and(|c|c.starts_with("financial_screen_"));
 let replay=install_fixture_variant_number_series(&base,dir.path(),false,signal_interval,false,dynamic,true,actual_math);
 let actual_pack=(actual_math&&!minute_math).then(||install_managed_math_pack(&base));let stream_package=automatic_stream.then(||install_automatic_stream_package(&base,dir.path()));
 let facts=install_execution_package_with_health(&base,dir.path(),false,actual_math||automatic_health||automatic_stream||provisional);let sizing=install_execution_package(&base,dir.path(),true);
 let broker=v2_case.map(|case|install_v2_broker_fixture(&base,dir.path(),case));
 let warden=v2_case.map(|_|crate::finance_authority::tests::spawn_mock_warden(crate::finance_authority::tests::MockBehavior::Allow));

 base.runtime().plugins.put_instance(&replay.plugin_ref,json!({"instanceRef":replay.plugin_ref,"pluginRef":replay.plugin_ref,"providerRef":replay.plugin_ref,"enabled":true,"activePackageSha256":replay.package_sha256,"configuration":{}}),&ctx("execution-replay-instance")).unwrap();
 let dynamic_fixture=if dynamic{Some(if v2_case==Some(STREAM_C5_PROFILE_CASE){setup_dynamic_execution_fixture_reads(&base,dir.path(),true,true,Some(0))}else if automatic_stream||v2_case==Some("financial_screen_managed_plan_metadata_round"){setup_dynamic_execution_fixture_reads(&base,dir.path(),true,true,Some(3))}else if automatic_health{setup_dynamic_execution_fixture_reads(&base,dir.path(),false,true,Some(1))}else{setup_dynamic_execution_fixture(&base,dir.path(),v2_case==Some("financial_screen_refresh")||managed_plan||automatic_stream,automatic||managed_plan)})}else{None};
 let financial_clock_offset=(v2_case==Some("financial_token_expire")).then(||Arc::new(std::sync::atomic::AtomicI64::new(0)));
 let db=std::path::Path::new(base.db()).canonicalize().unwrap();let owner=crate::local_owner_identity::LocalOwnerIdentity::for_database(&db).unwrap();let mut rt=(*base.runtime()).clone();if v2_case.is_some_and(|c|c.starts_with("financial_")||c.starts_with("settlement_")){rt.finance_authority=Arc::new(FixtureFinancialAuthority);}
 if let Some(offset)=&financial_clock_offset {rt.clock=Arc::new(FinancialWitnessClock{base:rt.clock.clone(),offset:offset.clone()});}
 rt.identity=Arc::new(crate::adapters::local::system::LocalOwnerIdentityPort::new(db.to_str().unwrap()).unwrap());
 let service=crate::service::TradeAssemblyService::from_runtime(base.db(),rt).for_authenticated_invocation(&owner.issuer,&owner.stable_identity_id,None,None);
 let c5_profile_pack=(matches!(v2_case,Some("financial_screen_managed_plan_c5_profile"|STREAM_C5_PROFILE_CASE))).then(||install_managed_minute_pack(&service));
 let actual_pack=if minute_math{Some(install_managed_minute_pack(&service))}else{actual_pack};
 for instance in service.runtime().plugins.list_instances().unwrap(){service.bind_owned_object("plugin_instance",instance["instanceRef"].as_str().unwrap()).unwrap();}
 let runtime=service.runtime();
 let mut native=crate::adapters::plugin_operations::LocalPluginOperations::with_external_host(runtime.storage.clone(),runtime.plugins.clone(),runtime.credentials.clone(),runtime.plugin_packages.clone(),runtime.clock.clone(),Arc::new(TracedFixtureSandbox));
 if let Some(warden)=&warden {native=native.with_broker_boundary(Arc::new(crate::broker_submission::LocalBrokerSubmissionBoundary::new(crate::broker_submission::BrokerSubmissionDependencies{storage:runtime.storage.clone(),plugins:runtime.plugins.clone(),plugin_packages:runtime.plugin_packages.clone(),credentials:runtime.credentials.clone(),capability_resolver:runtime.capability_resolver.clone(),clock:runtime.clock.clone(),leases:runtime.leases.clone(),owner:owner.clone().into()},Arc::new(crate::finance_authority::WardenSidecarAuthority::new(&warden.base_url,"test-warden-token-with-at-least-32-bytes",crate::finance_authority::REQUIRED_WARDEN_SERVICE_VERSION).unwrap()))));}
 *forward.0.lock().unwrap()=Some(native);
 if actual_math||automatic_health||automatic_stream||provisional{refresh_managed_math_account_health(&service,dir.path(),"bootstrap");}
 if v2_case==Some("financial_settlement_joint"){let health=service.handle_http("POST","/plugins/instances/fixture.broker.v2/health:refresh",json!({"idempotencyKey":"bootstrap-genuine-health-read"}));assert_eq!(health.status,200,"{}",health.body);assert_eq!(health.body["instance"]["health"]["connectivityChecked"],true,"{}",health.body);assert_eq!(health.body["instance"]["health"]["account"]["id"],"fixture.paper.provider","{}",health.body);}
 for instance in service.runtime().plugins.list_instances().unwrap(){service.bind_owned_object("plugin_instance",instance["instanceRef"].as_str().unwrap()).unwrap();}

 let now=service.runtime().clock.now_ms();let mut snapshot=json!({"instrument":"SPY","start":now-i64::try_from(signal_interval).unwrap(),"interval":signal_interval,"observedAtMs":now,"values":[100]});if minute_math{snapshot["fixtureFallingMinute"]=json!(true);}else if actual_math{snapshot["fixtureFallingDaily"]=json!(true);}else if managed_plan{snapshot["fixtureDynamicParity"]=json!(true);}
 let subject=InstrumentContext{instrument_id:"SPY".into(),asset_class:"equity".into(),instrument_family:"equity".into()};
 let program=crate::data_strategy::DataStrategy{version:1,nodes:vec![PipelineNode{graph_node_id:"exec_signal".into(),parameters:json!({"snapshot":snapshot,"digest":canonical_sha256(&snapshot).unwrap()}),context:DataContext{instruments:vec![subject.clone()],interval_ms:Some(60000)},input_contexts:BTreeMap::new()}],bindings:vec![],trade_instruments:vec![subject],entry:crate::data_strategy::Rule::Compare{left:crate::data_strategy::Operand::Output{node:"exec_signal".into(),port:"value".into(),instrument:"SPY".into(),sample:crate::data_strategy::Sample::Current},op:crate::data_strategy::Comparison::Greater,right:crate::data_strategy::Operand::Number{value:0.0}},exit:crate::data_strategy::Rule::IsTrue{value:crate::data_strategy::Operand::Boolean{value:false}}};
 let mut spec:Value=serde_json::from_str(include_str!("../../../examples/strategy-spec/v3/valid/static-equity.json")).unwrap();
 spec["stages"]["evaluate"]["substeps"][0]["config"]=json!({(crate::data_strategy::CONFIG_KEY):program});
 let policy=json!({"schemaVersion":"tradeassembly.order_plan_policy.v1","calculationNode":"exec_calc","semanticsVersion":"fixture.execution.v1","sourceNodes":{"account_data":"exec_account","instrument_metadata":"exec_metadata","pricing_quote":"exec_quote"},"parameters":{"quantity":"0.4"},"positionAction":"buy_to_open","timeInForce":"day","feeCashCap":"1","maxPurchaseCash":"50","maxPremiumGross":"100","maxQuantity":"1","maximumAskMultiple":"1","maxSignalAgeMs":600000,"maxSnapshotAgeMs":30000,"quoteProfiles":["fixture-quote.v1"]});
 spec["stages"]["sizing"]["substeps"][0]["config"]=json!({"tradeassembly.order_plan":policy});
 let mut bindings=json!({"req_bars":{"pluginInstanceRef":"local-data","pluginRef":"tradeassembly.local-data","operationId":"marketdata.bars.read_v1"}});
 for (id,op,p,schemas,stage) in [("exec_signal","replay",&replay,vec![if actual_math{"schema://tradeassembly/number-series@1"}else{"schema://test/series@1"}],"evaluate"),("exec_account","execution_account",&facts,vec![obs::ACCOUNT_SCHEMA],"sizing"),("exec_metadata","execution_metadata",&facts,vec![obs::METADATA_SCHEMA],"sizing"),("exec_quote","execution_quote",&facts,vec![obs::QUOTE_SCHEMA],"sizing"),("exec_calc","plan_calculate",&sizing,vec![tradeassembly_plugin_sdk::execution_calculation::INPUT_SCHEMA,tradeassembly_plugin_sdk::execution_calculation::OUTPUT_SCHEMA],"sizing")]{
  let capability=if op=="replay"{"test.capture.replay@1".to_string()}else{format!("test.execution.{op}@1")};
  let mut r=spec["capability_requirements"]["required"][0].clone();r["requirement_id"]=json!(id);r["capability"]=json!(capability);r["stage_refs"]=json!([stage]);r["substep_refs"]=json!([]);r["dependency_refs"]=json!([]);r["constraints"]=json!({"schema_refs":schemas,"data_shapes":[],"fields":[],"input_paths":[],"operations":[],"deterministic":false,"replayable":false});spec["capability_requirements"]["required"].as_array_mut().unwrap().push(r);
  bindings[id]=json!({"pluginInstanceRef":p.plugin_ref,"pluginRef":p.plugin_ref,"operationId":op});if p.plugin_ref==facts.plugin_ref{bindings[id]["accountRef"]=json!("account://fixture.execution.facts/fixture.paper.provider");}
  service.runtime().storage.put_json("entitlement_grants",&capability,json!({"grantId":capability,"profile":"local_full","source":"test","capability":capability,"effect":"allow","state":"active","scope":"global","sourceType":"test","sourceRef":null,"precedence":10,"limits":{},"issuedAt":null,"expiresAt":null,"revokedAt":null,"reason":null}),&ctx("execution-grants")).unwrap();
 }
 if let Some(broker)=&broker {
  let mut r=spec["capability_requirements"]["required"][0].clone();r["requirement_id"]=json!("exec_broker");r["capability"]=json!(crate::broker_submission::v2::SUBMIT_CAPABILITY);r["stage_refs"]=json!(["order_strategy"]);r["substep_refs"]=json!([]);r["dependency_refs"]=json!([]);r["constraints"]=json!({"schema_refs":[tradeassembly_plugin_sdk::broker_v2::SUBMIT_SCHEMA,tradeassembly_plugin_sdk::broker_v2::OBSERVATION_SCHEMA],"data_shapes":[],"fields":[],"input_paths":[],"operations":[],"deterministic":false,"replayable":false});spec["capability_requirements"]["required"].as_array_mut().unwrap().push(r);
  bindings["exec_broker"]=json!({"pluginInstanceRef":broker.plugin_ref,"pluginRef":broker.plugin_ref,"operationId":crate::broker_submission::v2::SUBMIT_OPERATION,"accountRef":format!("account://{}/fixture.paper.provider",broker.plugin_ref)});
  if v2_case.is_some_and(|c|c.starts_with("financial_lookup_v3_")){bindings["exec_broker::broker.lookup"]=json!({"pluginInstanceRef":broker.plugin_ref,"pluginRef":broker.plugin_ref,"operationId":tradeassembly_plugin_sdk::broker_lookup_v3::OPERATION_ID,"accountRef":format!("account://{}/fixture.paper.provider",broker.plugin_ref)});}
 }
 if let Some((screen,_))=&dynamic_fixture{configure_dynamic_execution_spec(&service,&mut spec,&mut bindings,&replay,screen,&snapshot);}
 if automatic{spec["stages"]["exit_policy"]["enabled"]=json!(false);configure_dispatch_calendar_fixture(&service,&mut spec);spec["stages"]["market_clock"]["policy"]["session_triggers"][0]["offset_ms"]=json!(if automatic_health{600000}else{0});spec["stages"]["market_clock"]["policy"]["session_triggers"][0]["missed_run"]["max_lateness_ms"]=json!(600000);bindings["calendar"]=json!({"pluginInstanceRef":replay.plugin_ref,"pluginRef":replay.plugin_ref,"operationId":"calendar"});}

 if managed_plan{configure_managed_plan_native_spec(&service,&mut spec,&mut bindings,&replay);}
 if v2_case.is_some_and(|c|c.starts_with("financial_screen_managed_plan_provisional")){
  spec["stages"]["exit_policy"]["config"]["tradeassembly.managed_exit.v1"]["entryBasis"]=json!("provider_reported_average_fill");
  let broker=broker.as_ref().unwrap();
  for (dep,op) in [("broker.lookup",tradeassembly_plugin_sdk::broker_lookup_v3::OPERATION_ID),("broker.cash_settlement",tradeassembly_plugin_sdk::settlement_observation_v2::CASH_OPERATION),("broker.close_settlement",tradeassembly_plugin_sdk::settlement_observation_v2::CLOSE_OPERATION)]{bindings[format!("exec_broker::{dep}")]=json!({"pluginInstanceRef":broker.plugin_ref,"pluginRef":broker.plugin_ref,"operationId":op,"accountRef":format!("account://{}/fixture.paper.provider",broker.plugin_ref)});}
 }

 if let Some(stream)=&stream_package{configure_automatic_stream_spec(&service,&mut spec,&mut bindings,&replay,stream);}
 if let Some(pack)=&actual_pack{configure_managed_math_native_spec(&service,&mut spec,&mut bindings,pack);}
 if managed {spec["stages"]["exit_policy"]["enabled"]=json!(true);spec["stages"]["exit_policy"]["policy"]=json!({"monitoring":["synthetic"],"triggers":[{"id":"stop_loss","kind":"price","scope":"full_position"},{"id":"trailing","kind":"price","scope":"full_position"}],"composition":"priority","precedence":["stop_loss","trailing"],"end_of_data":"preserve_open_positions"});spec["stages"]["exit_policy"]["config"]["tradeassembly.managed_exit.v1"]=json!({"rules":{"schemaVersion":"tradeassembly.position_exit_rules.v1","priceBasis":"bid","stopLossRatio":"0.1","trailingRatio":"0.2","trailingStart":{"kind":"immediate"},"reversalSignal":null,"precedence":["stop_loss","trailing"],"maxQuoteAgeMs":30000},"entryBasis":"provider_final_gross_excluding_fees","feeCashCap":"1","maxLimitSlippageRatio":"0.01","timeInForce":"day","maxReversalAgeMs":30000});}
 if let Some(pack)=&c5_profile_pack {
  for (index,operation) in ["indicator.ema.minute","indicator.tsi.minute"].iter().enumerate(){
   let mut req=spec["capability_requirements"]["required"][0].clone();let id=format!("profile_math_{index}");
   req["requirement_id"]=json!(id);req["capability"]=json!(format!("{operation}@1"));req["stage_refs"]=json!(["evaluate"]);req["substep_refs"]=json!([]);req["dependency_refs"]=json!([]);req["constraints"]=json!({});
   spec["capability_requirements"]["required"].as_array_mut().unwrap().push(req);
   bindings[&id]=json!({"pluginInstanceRef":"managed-real-calculation","pluginRef":pack.plugin_ref,"operationId":operation});
  }
 }
 let validation=crate::spec::validate_strategy_spec_report(&spec);assert!(validation.valid,"{validation:?}");
 let created=service.handle_http("POST","/product/strategies/create",json!({"name":"Authored native execution fixture","spec":spec,"idempotencyKey":"execution-create"}));assert_eq!(created.status,201,"{}",created.body);
 let id=created.body["body"]["strategy"]["id"].as_str().unwrap();let published=service.handle_http("POST","/product/strategies/publish",json!({"strategyId":id,"expectedDraftHash":created.body["body"]["draft"]["draftHash"],"idempotencyKey":"execution-publish"}));assert_eq!(published.body["body"]["published"],true,"{}",published.body);
 let scope=data_plans::PlanScope{strategy_id:id.into(),strategy_version_id:published.body["body"]["version"]["id"].as_str().unwrap().into(),strategy_spec_hash:published.body["body"]["version"]["specHash"].as_str().unwrap().into()};
 let graph=service.handle_http("POST","/capability-graph-revisions",json!({"configId":"execution-fixture","strategyId":scope.strategy_id,"strategyVersionId":scope.strategy_version_id,"strategySpecHash":scope.strategy_spec_hash,"mode":"paper","bindings":bindings,"idempotencyKey":"execution-graph"}));assert_eq!(graph.body["revision"]["graph"]["ok"],true,"{}",graph.body["revision"]["graph"]["blockers"]);let revision=graph.body["revision"]["revisionId"].as_str().unwrap();
 if let Some(case)=v2_case{activate_native_typed_execution(&service,&scope,revision,case);}
 if automatic_health{exercise_native_automatic_health_refresh(&service,&scope,revision,&snapshot,dir.path());if let Some((_,server))=dynamic_fixture{server.join().unwrap();}return;}
 let prepared=if automatic_stream{let seed_end=service.runtime().clock.trusted_now_ms().unwrap();crate::service::ServiceResponse::ok(prepare_automatic_stream_entry_plan(&service,&scope,revision,seed_end-1000,seed_end,"SPY","stream-initial"))}else if dynamic{crate::service::ServiceResponse::ok(prepare_dynamic_execution_plan(&service,&scope,revision,"initial","SPY"))}else{service.handle_http("POST","/product/strategies/data-plans/prepare",json!({"scope":scope,"capabilityGraphRevisionId":revision,"mode":"paper","idempotencyKey":"execution-signal-plan"}))};assert_eq!(prepared.status,200,"{}",prepared.body);
 if automatic_stream{exercise_native_automatic_stream(&service,&scope,revision,&prepared.body,dir.path(),matches!(v2_case,Some(STREAM_REBUILD_VALIDATION_CASE|STREAM_WARMUP_VALIDATION_CASE)),v2_case==Some(STREAM_WARMUP_VALIDATION_CASE));if let Some((_,server))=dynamic_fixture{if v2_case==Some(STREAM_C5_PROFILE_CASE){fs::write(dir.path().join("c5-calendar-stop"),b"stop").unwrap();}server.join().unwrap();}return;}
 let step=json!({"runId":"execution-signal","planRevisionId":prepared.body["plan"]["revisionId"],"window":{"eventStartMs":now-i64::try_from(signal_interval).unwrap(),"eventEndMs":now,"asOfMs":service.runtime().clock.now_ms()},"expectedCheckpointSha256":null});
 let signal=service.handle_http("POST","/product/strategies/data-runs/step",json!({"step":step,"idempotencyKey":"execution-signal-step"}));assert_eq!(signal.status,200,"{}",signal.body);assert_eq!(signal.body["receipt"]["signals"][0]["entry"],json!({"status":"ready","value":true}));
 if matches!(v2_case,Some("financial_joint"|"financial_settlement_joint")) {let root=dir.keep();prepare_financial_joint_driver(&service,&root,&scope,revision,&prepared.body,&signal.body,&warden.as_ref().unwrap().base_url);return;}
 if automatic{exercise_native_automatic_cycle(&service,&scope,revision,&snapshot,dir.path(),background);if managed&&!background {exercise_native_managed_close(&service,&scope,revision,dir.path());}
 if let Some((_,server))=dynamic_fixture{server.join().unwrap();}return;}
 let orders=service.runtime().storage.list_json("orders").unwrap();let positions=service.runtime().storage.list_json("positions").unwrap();
 let acquire=|node:&str,schema:&str,key:&str| collections::acquire(&service,collections::CollectionCommand{scope:scope.clone(),capability_graph_revision:revision.into(),acquisition_node:node.into(),mode:"paper".into(),response_schema_ref:schema.into(),input:json!({})},&ctx(key)).unwrap().collection_id;
 let command=plans::PrepareCommand{scope:scope.clone(),capability_graph_revision:revision.into(),mode:"paper".into(),reserve_cash:true,signal_receipt_sha256:signal.body["receipt"]["receiptSha256"].as_str().unwrap().into(),account_collection_id:acquire("exec_account",obs::ACCOUNT_SCHEMA,"execution-account"),metadata_collection_id:acquire("exec_metadata",obs::METADATA_SCHEMA,"execution-metadata"),quote_collection_id:acquire("exec_quote",obs::QUOTE_SCHEMA,"execution-quote")};
 service.bind_owned_object("strategy","other-owned-strategy").unwrap();let before_wrong_scope=service.runtime().storage.list_json("plugin_operation_receipts").unwrap();let wrong_scope=service.call_mcp_tool("tradeassembly.strategy.order_plan.prepare",json!({"strategyId":"other-owned-strategy","orderPlan":command,"accountMode":"paper","idempotencyKey":"wrong-authority-resource"}));assert_eq!(wrong_scope["isError"],true);assert_eq!(service.runtime().storage.list_json("plugin_operation_receipts").unwrap(),before_wrong_scope);
 if matches!(v2_case,Some("financial_token_revoke"|"financial_token_expire")){exercise_financial_witness_refusal(&service,command,financial_clock_offset);return;}
 let proposal=if v2_case.is_some_and(|c|c.starts_with("financial_")){financial_native_call(&service,crate::service::order_plans::remote::FinancialOperation::Prepare{order_plan:command.clone()},"execution-proposal")}else{service.handle_http("POST","/product/strategies/order-plans/prepare",json!({"orderPlan":command,"accountMode":"paper","idempotencyKey":"execution-proposal"}))};assert_eq!(proposal.status,200,"{}",proposal.body);assert_eq!(proposal.body["purchaseCash"],"41");assert_eq!(proposal.body["order"]["quantity"],"0.4");assert_eq!(proposal.body["brokerDispatchAllowed"],false);assert_eq!(proposal.body["cashReservedAtPreparation"],true);
 let plan_id=proposal.body["planId"].as_str().unwrap();
 if v2_case==Some("financial_validation_rounds"){exercise_native_entry_validation_rounds(&service,plan_id);return;}
 let reserved=if !dynamic {
 let repeat=service.handle_http("POST","/product/strategies/order-plans/prepare",json!({"orderPlan":command,"accountMode":"paper","idempotencyKey":"execution-proposal-new-transport"}));assert_eq!(repeat.status,200,"{}",repeat.body);assert_eq!(repeat.body["planId"],proposal.body["planId"],"new transport keys must not create another entry");
let reserved=if v2_case.is_some_and(|c|c.starts_with("financial_")){financial_native_call(&service,crate::service::order_plans::remote::FinancialOperation::Reserve{scope:scope.clone(),plan_id:plan_id.into()},"execution-reserve")}else{service.handle_http("POST","/product/strategies/order-plans/reserve",json!({"scope":scope,"planId":plan_id,"accountMode":"paper","idempotencyKey":"execution-reserve"}))};assert_eq!(reserved.status,200,"{}",reserved.body);assert_eq!(reserved.body["cashReserved"],"41");assert_eq!(reserved.body["brokerDispatchAllowed"],false);
 let again=service.handle_http("POST","/product/strategies/order-plans/reserve",json!({"scope":scope,"planId":plan_id,"accountMode":"paper","idempotencyKey":"execution-reserve-retry"}));assert_eq!(again.body["cashReserved"],"41","{}",again.body);
 let foreign=service.for_authenticated_invocation("fixture","foreign",None,None);for (tool,body) in [("tradeassembly.strategy.order_plan.prepare",json!({"orderPlan":command,"idempotencyKey":"foreign-prepare"})),("tradeassembly.strategy.order_plan.reserve",json!({"scope":scope,"planId":plan_id,"idempotencyKey":"foreign-reserve"})),("tradeassembly.strategy.order_plan.release",json!({"scope":scope,"planId":plan_id,"idempotencyKey":"foreign-release"}))]{assert_eq!(foreign.call_mcp_tool(tool,body)["isError"],true);}
 Some(reserved)
 }else{None};
 if let Some(case)=v2_case {exercise_native_v2_broker(&service,&scope,revision,plan_id,&policy,dir.path(),case);if let Some((_,server))=dynamic_fixture{server.join().unwrap();}return;}
 let reserved=reserved.expect("non-screen baseline includes explicit reserve qualification");
 let released=service.handle_http("POST","/product/strategies/order-plans/release",json!({"scope":scope,"planId":plan_id,"accountMode":"paper","idempotencyKey":"release-proposal"}));assert_eq!(released.status,200,"{}",released.body);assert_eq!(released.body["releasedCash"],"41");assert_eq!(released.body["brokerDispatchAllowed"],false);
 let repeated_release=service.call_mcp_tool("tradeassembly.strategy.order_plan.release",json!({"scope":scope,"planId":plan_id,"accountMode":"paper","idempotencyKey":"release-proposal-replay"}));assert_ne!(repeated_release["isError"],true,"{repeated_release}");
 let cancelled=service.call_mcp_tool("tradeassembly.strategy.order_plan.reserve",json!({"scope":scope,"planId":plan_id,"accountMode":"paper","idempotencyKey":"cancelled-reserve"}));assert_eq!(cancelled["isError"],true,"{cancelled}");
 write_screen_interface_evidence("execution_plan","release.json",&released.body);
 assert_eq!(service.runtime().storage.list_json("orders").unwrap(),orders);assert_eq!(service.runtime().storage.list_json("positions").unwrap(),positions);
 write_screen_interface_evidence("execution_plan","proposal.json",&proposal.body);write_screen_interface_evidence("execution_plan","reservation.json",&reserved.body);
}

fn exercise_native_entry_validation_rounds(
    s: &crate::service::TradeAssemblyService,
    plan_id: &str,
) {
    use crate::service::order_plans::decision;
    let activation = "fixture-v2-activation";
    let (plan, run, _, _) = decision::entry_inputs(s, plan_id, activation, true).unwrap();
    let operations = s.runtime().storage.list_json("plugin_operation_receipts").unwrap();
    let cash = s.runtime().storage.list_json("execution_cash_reservations_v1").unwrap();
    let attempts = s.runtime().storage.list_json("execution_attempts").unwrap();
    let index = s.runtime().storage.get_json("data_evaluation_receipt_hash_index_v1", &plan.command.signal_receipt_sha256).unwrap().unwrap();
    let receipt_key = index["receiptKey"].as_str().unwrap();
    for (namespace, key, field, changed) in [
        ("execution_configs", run["configId"].as_str().unwrap(), "strategySpecHash", json!("tampered-configuration")),
        ("execution_controls", activation, "paused", json!(true)),
        ("data_evaluation_receipts_v1", receipt_key, "receiptSha256", json!("0".repeat(64))),
    ] {
        let original = s.runtime().storage.get_json(namespace, key).unwrap().unwrap();
        let mut invalid = original.clone();
        invalid[field] = changed;
        s.runtime().storage.put_json(namespace, key, invalid, &ctx("entry-round-mutation")).unwrap();
        assert!(decision::entry_inputs(s, plan_id, activation, true).is_err(), "fresh round accepted {namespace} drift");
        s.runtime().storage.put_json(namespace, key, original, &ctx("entry-round-restore")).unwrap();
    }
    let foreign = s.for_authenticated_invocation("fixture", "foreign-entry-round", None, None);
    assert!(decision::entry_inputs(&foreign, plan_id, activation, true).is_err());
    decision::entry_inputs(s, plan_id, activation, true).unwrap();
    assert_eq!(s.runtime().storage.list_json("plugin_operation_receipts").unwrap(), operations);
    assert_eq!(s.runtime().storage.list_json("execution_cash_reservations_v1").unwrap(), cash);
    assert_eq!(s.runtime().storage.list_json("execution_attempts").unwrap(), attempts);
    assert!(s.runtime().storage.list_json("execution_order_plan_submissions_v2").unwrap().is_empty());
    write_screen_interface_evidence("entry_validation", "round-boundaries.json", &json!({"status":"PASS","configurationDriftRefused":true,"pausedAuthorityRefused":true,"tamperedSignalRefused":true,"foreignOwnerRefused":true,"restoredContextAccepted":true,"newProviderInvocations":0,"newAttempts":0,"newSubmissions":0,"cashUnchanged":true}));
}
#[test]
#[ignore="focused native entry validation round freshness and evidence invalidation"]
fn native_entry_validation_rounds_reject_configuration_authority_and_tampered_signal() {
    crate::build_identity::install("1111111111111111111111111111111111111111").unwrap();
    native_execution_plan_fixture(Some("financial_validation_rounds"));
}
