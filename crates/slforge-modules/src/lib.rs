//! Statically linked Rust modules and explicitly exported services.
#![forbid(unsafe_code)]

pub mod abi;

use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::{BTreeMap, VecDeque};

const MAX_EVENTS: usize = 256;
// Together with MAX_EVENTS and the payload limit, these bound one encoded event drain.
const MAX_EVENT_NAME_BYTES: usize = 1024;
const PARITY_EVEN: i32 = 0;
const PARITY_ODD: i32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Parameter {
    pub name: String,
    pub cs_type: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Method {
    pub name: String,
    pub cs_name: String,
    pub parameters: Vec<Parameter>,
    pub result: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Dto {
    pub name: String,
    pub fields: Vec<Parameter>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EnumValue {
    pub name: String,
    pub value: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EnumType {
    pub name: String,
    pub values: Vec<EnumValue>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub name: String,
    pub cs_name: String,
    pub payload: String,
}

/// Explicit public contract. Internal Rust types are not exported automatically.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Contract {
    pub service_id: String,
    pub version: u32,
    pub namespace: String,
    pub class_name: String,
    pub dtos: Vec<Dto>,
    pub enums: Vec<EnumType>,
    pub methods: Vec<Method>,
    pub events: Vec<Event>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceEvent {
    pub service: String,
    pub version: u32,
    pub name: String,
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServiceError {
    pub code: String,
    pub message: String,
}
impl ServiceError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// Methods are registered by service, not in a global operation enum.
pub trait Service: Any {
    fn call(&mut self, method: &str, args: &[u8]) -> Result<Vec<u8>, ServiceError>;
    fn take_events(&mut self) -> Vec<ServiceEvent> {
        Vec::new()
    }
    fn take_dropped_events(&mut self) -> usize {
        0
    }
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

pub trait GameModule {
    fn id(&self) -> &str;
    fn version(&self) -> u32;
    fn dependencies(&self) -> &[(&str, u32)] {
        &[]
    }
    fn register(&self, app: &mut ModuleContext<'_>) -> Result<(), String>;
}

struct Entry {
    owner: String,
    contract: Contract,
    service: Box<dyn Service>,
}

struct ModuleEntry {
    version: u32,
    dependencies: Vec<String>,
}

#[derive(Default)]
pub struct GameApp {
    modules: BTreeMap<String, ModuleEntry>,
    services: BTreeMap<String, Entry>,
    events: VecDeque<ServiceEvent>,
    dropped_events: usize,
}

pub struct ModuleContext<'a> {
    owner: &'a str,
    app: &'a mut GameApp,
}

impl ModuleContext<'_> {
    pub fn register_service(
        &mut self,
        contract: Contract,
        service: impl Service + 'static,
    ) -> Result<(), String> {
        if contract.service_id.is_empty()
            || contract.service_id.len() > MAX_EVENT_NAME_BYTES
            || contract.version == 0
            || contract
                .events
                .iter()
                .any(|event| event.name.len() > MAX_EVENT_NAME_BYTES)
        {
            return Err("invalid service identity".into());
        }
        if self.app.services.contains_key(&contract.service_id) {
            return Err("duplicate service ID".into());
        }
        self.app.services.insert(
            contract.service_id.clone(),
            Entry {
                owner: self.owner.into(),
                contract,
                service: Box::new(service),
            },
        );
        Ok(())
    }
}

impl GameApp {
    pub fn register_module(&mut self, module: &impl GameModule) -> Result<(), String> {
        let id = module.id();
        if id.is_empty() || module.version() == 0 || self.modules.contains_key(id) {
            return Err("invalid or duplicate module".into());
        }
        for (dependency, version) in module.dependencies() {
            if self.modules.get(*dependency).map(|entry| entry.version) != Some(*version) {
                return Err(format!("missing module {dependency} version {version}"));
            }
        }
        if let Err(error) = module.register(&mut ModuleContext {
            owner: id,
            app: self,
        }) {
            self.services.retain(|_, entry| entry.owner != id);
            return Err(error);
        }
        self.modules.insert(
            id.into(),
            ModuleEntry {
                version: module.version(),
                dependencies: module
                    .dependencies()
                    .iter()
                    .map(|(id, _)| (*id).into())
                    .collect(),
            },
        );
        Ok(())
    }

    pub fn unregister_module(&mut self, id: &str) -> bool {
        if self
            .modules
            .values()
            .any(|entry| entry.dependencies.iter().any(|dependency| dependency == id))
        {
            return false;
        }
        if self.modules.remove(id).is_none() {
            return false;
        }
        self.services.retain(|_, entry| entry.owner != id);
        self.events
            .retain(|event| self.services.contains_key(&event.service));
        true
    }

    pub fn service_mut<T: Service>(&mut self, id: &str) -> Option<&mut T> {
        self.services
            .get_mut(id)?
            .service
            .as_any_mut()
            .downcast_mut()
    }

    pub fn contracts(&self) -> Vec<Contract> {
        self.services
            .values()
            .map(|entry| entry.contract.clone())
            .collect()
    }

    pub fn call(
        &mut self,
        service: &str,
        version: u32,
        method: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, ServiceError> {
        let entry = self
            .services
            .get_mut(service)
            .ok_or_else(|| ServiceError::new("not_found", "service not found"))?;
        if entry.contract.version != version {
            return Err(ServiceError::new(
                "version_mismatch",
                "service version mismatch",
            ));
        }
        if !entry
            .contract
            .methods
            .iter()
            .any(|item| item.name == method)
        {
            return Err(ServiceError::new("not_found", "method not exported"));
        }
        entry.service.call(method, args)
    }

    pub fn drain_events(&mut self) -> Vec<ServiceEvent> {
        for (id, entry) in &mut self.services {
            self.dropped_events = self
                .dropped_events
                .saturating_add(entry.service.take_dropped_events());
            for event in entry.service.take_events() {
                let valid = event.service == *id
                    && event.version == entry.contract.version
                    && entry
                        .contract
                        .events
                        .iter()
                        .any(|item| item.name == event.name)
                    && event.payload.len() <= 1024;
                if valid && self.events.len() < MAX_EVENTS {
                    self.events.push_back(event);
                } else {
                    self.dropped_events = self.dropped_events.saturating_add(1);
                }
            }
        }
        self.events.drain(..).collect()
    }

    pub fn take_dropped_events(&mut self) -> usize {
        std::mem::take(&mut self.dropped_events)
    }
}

/// Demonstrates an exported native module without pretending to implement client audio.
pub struct CounterModule;

/// Modules deliberately linked into the server and available to the exporter.
pub fn register_builtin_modules(app: &mut GameApp) -> Result<(), String> {
    app.register_module(&CounterModule)
}

impl GameModule for CounterModule {
    fn id(&self) -> &str {
        "slforge.example.counter"
    }
    fn version(&self) -> u32 {
        1
    }
    fn register(&self, app: &mut ModuleContext<'_>) -> Result<(), String> {
        app.register_service(counter_contract(), CounterService::default())
    }
}

#[derive(Default)]
pub struct CounterService {
    value: i64,
    events: Vec<ServiceEvent>,
    dropped_events: usize,
    history: Vec<i64>,
}

impl CounterService {
    pub fn value(&self) -> i64 {
        self.value
    }
    pub fn increment(&mut self, amount: i64) -> Result<i64, ServiceError> {
        self.value = self
            .value
            .checked_add(amount)
            .ok_or_else(|| ServiceError::new("overflow", "counter overflow"))?;
        if self.history.len() == 32 {
            self.history.remove(0);
        }
        self.history.push(self.value);
        if self.events.len() == MAX_EVENTS {
            self.dropped_events = self.dropped_events.saturating_add(1);
            return Ok(self.value);
        }
        let mut payload = abi::Writer::default();
        payload.i64(self.value);
        self.events.push(ServiceEvent {
            service: "slforge.example.counter".into(),
            version: 1,
            name: "changed".into(),
            payload: payload.into_bytes(),
        });
        Ok(self.value)
    }
}

impl Service for CounterService {
    fn call(&mut self, method: &str, args: &[u8]) -> Result<Vec<u8>, ServiceError> {
        let mut args = abi::Reader::new(args);
        let mut out = abi::Writer::default();
        match method {
            "get" => {
                args.finish()?;
                out.i64(self.value);
            }
            "history" => {
                args.finish()?;
                let len = u32::try_from(self.history.len())
                    .map_err(|_| ServiceError::new("overflow", "history too large"))?;
                out.u32(len);
                for value in &self.history {
                    out.i64(*value);
                }
            }
            "parity" => {
                args.finish()?;
                out.i32(if self.value % 2 == 0 {
                    PARITY_EVEN
                } else {
                    PARITY_ODD
                });
            }
            "increment" => {
                let amount = args.i64()?;
                args.finish()?;
                out.i64(self.increment(amount)?);
            }
            _ => return Err(ServiceError::new("not_found", "method not found")),
        }
        Ok(out.into_bytes())
    }
    fn take_events(&mut self) -> Vec<ServiceEvent> {
        std::mem::take(&mut self.events)
    }
    fn take_dropped_events(&mut self) -> usize {
        std::mem::take(&mut self.dropped_events)
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

pub fn counter_contract() -> Contract {
    Contract {
        service_id: "slforge.example.counter".into(),
        version: 1,
        namespace: "SLForge.Counter".into(),
        class_name: "CounterService".into(),
        dtos: vec![Dto {
            name: "CounterSnapshot".into(),
            fields: vec![Parameter {
                name: "value".into(),
                cs_type: "long".into(),
            }],
        }],
        enums: vec![EnumType {
            name: "CounterParity".into(),
            values: vec![
                EnumValue {
                    name: "Even".into(),
                    value: PARITY_EVEN,
                },
                EnumValue {
                    name: "Odd".into(),
                    value: PARITY_ODD,
                },
            ],
        }],
        methods: vec![
            Method {
                name: "get".into(),
                cs_name: "GetAsync".into(),
                parameters: vec![],
                result: "CounterSnapshot".into(),
            },
            Method {
                name: "increment".into(),
                cs_name: "IncrementAsync".into(),
                parameters: vec![Parameter {
                    name: "amount".into(),
                    cs_type: "long".into(),
                }],
                result: "CounterSnapshot".into(),
            },
            Method {
                name: "history".into(),
                cs_name: "GetHistoryAsync".into(),
                parameters: vec![],
                result: "IReadOnlyList<CounterSnapshot>".into(),
            },
            Method {
                name: "parity".into(),
                cs_name: "GetParityAsync".into(),
                parameters: vec![],
                result: "CounterParity".into(),
            },
        ],
        events: vec![Event {
            name: "changed".into(),
            cs_name: "Changed".into(),
            payload: "CounterSnapshot".into(),
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_event_backlog_is_bounded_and_losses_are_reported() {
        let mut app = GameApp::default();
        app.register_module(&CounterModule).unwrap();
        let counter = app
            .service_mut::<CounterService>("slforge.example.counter")
            .unwrap();
        for _ in 0..(MAX_EVENTS + 3) {
            counter.increment(1).unwrap();
        }
        assert_eq!(app.drain_events().len(), MAX_EVENTS);
        assert_eq!(app.take_dropped_events(), 3);
    }

    #[test]
    fn service_rejects_event_identifiers_that_cannot_fit_a_bounded_drain() {
        let mut app = GameApp::default();
        let mut contract = counter_contract();
        contract.events[0].name = "x".repeat(MAX_EVENT_NAME_BYTES + 1);
        let mut context = ModuleContext {
            owner: "test",
            app: &mut app,
        };
        assert!(
            context
                .register_service(contract, CounterService::default())
                .is_err()
        );
    }

    fn encode_i64(value: i64) -> Vec<u8> {
        let mut out = abi::Writer::default();
        out.i64(value);
        out.into_bytes()
    }
    fn decode_i64(bytes: &[u8]) -> i64 {
        let mut r = abi::Reader::new(bytes);
        let value = r.i64().unwrap();
        r.finish().unwrap();
        value
    }

    #[test]
    fn module_registration_service_calls_events_and_removal() {
        let mut app = GameApp::default();
        app.register_module(&CounterModule).unwrap();
        assert!(app.register_module(&CounterModule).is_err());
        assert_eq!(
            decode_i64(
                &app.call("slforge.example.counter", 1, "increment", &encode_i64(3))
                    .unwrap()
            ),
            3
        );
        assert_eq!(
            app.service_mut::<CounterService>("slforge.example.counter")
                .unwrap()
                .value(),
            3
        );
        let events = app.drain_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].name, "changed");
        assert_eq!(decode_i64(&events[0].payload), 3);
        assert_eq!(
            app.call("slforge.example.counter", 2, "get", &[])
                .unwrap_err()
                .code,
            "version_mismatch"
        );
        assert_eq!(
            app.call("slforge.example.counter", 1, "increment", &[1, 2, 3])
                .unwrap_err()
                .code,
            "invalid_argument"
        );
        assert!(app.unregister_module("slforge.example.counter"));
        assert_eq!(
            app.call("slforge.example.counter", 1, "get", &[])
                .unwrap_err()
                .code,
            "not_found"
        );
    }

    #[test]
    fn direct_native_calls_deliver_events_and_dependencies_block_removal() {
        struct Dependent;
        impl GameModule for Dependent {
            fn id(&self) -> &str {
                "dependent"
            }
            fn version(&self) -> u32 {
                1
            }
            fn dependencies(&self) -> &[(&str, u32)] {
                &[("slforge.example.counter", 1)]
            }
            fn register(&self, _: &mut ModuleContext<'_>) -> Result<(), String> {
                Ok(())
            }
        }
        let mut app = GameApp::default();
        assert!(app.register_module(&Dependent).is_err());
        app.register_module(&CounterModule).unwrap();
        app.register_module(&Dependent).unwrap();
        assert!(!app.unregister_module("slforge.example.counter"));
        app.service_mut::<CounterService>("slforge.example.counter")
            .unwrap()
            .increment(2)
            .unwrap();
        let events = app.drain_events();
        assert_eq!(decode_i64(&events[0].payload), 2);
        assert!(app.unregister_module("dependent"));
        assert!(app.unregister_module("slforge.example.counter"));
    }

    #[test]
    fn failed_registration_removes_services_it_added() {
        struct Failing;
        impl GameModule for Failing {
            fn id(&self) -> &str {
                "failing"
            }
            fn version(&self) -> u32 {
                1
            }
            fn register(&self, app: &mut ModuleContext<'_>) -> Result<(), String> {
                app.register_service(counter_contract(), CounterService::default())?;
                Err("startup failed".into())
            }
        }
        let mut app = GameApp::default();
        assert!(app.register_module(&Failing).is_err());
        assert!(app.contracts().is_empty());
        assert!(app.register_module(&CounterModule).is_ok());
    }
}
