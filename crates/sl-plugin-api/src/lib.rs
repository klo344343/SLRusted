//! Statically registered Rust event handlers for SLRusted.
//!
//! This is an in-process API for trusted Rust code. It does not load dynamic libraries,
//! isolate handlers, provide a stable binary ABI, or claim LabAPI event compatibility.
//! Callbacks run synchronously in registration order and a panic propagates to the caller.

#![forbid(unsafe_code)]

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::Weak;
use std::sync::atomic::{AtomicU64, Ordering};

/// An event whose default action can be suppressed by a handler.
pub trait Cancellable {
    fn cancel(&mut self);
    fn is_cancelled(&self) -> bool;
}

/// An opaque registration token. It is valid only for the bus that issued it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubscriptionId {
    event_type: TypeId,
    id: u64,
}

/// An opaque lifetime group for removing all of one owner's subscriptions together.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubscriptionGroup(u64);

/// No further listener identifiers can be assigned by this bus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RegistrationExhausted;

impl fmt::Display for RegistrationExhausted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("event subscription identifiers exhausted")
    }
}

impl std::error::Error for RegistrationExhausted {}

type Callback = Box<dyn FnMut(&mut dyn Any) + Send + Sync>;
static NEXT_SUBSCRIPTION: AtomicU64 = AtomicU64::new(0);
static NEXT_GROUP: AtomicU64 = AtomicU64::new(0);

fn next_subscription(counter: &AtomicU64) -> Result<u64, RegistrationExhausted> {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_add(1)
        })
        .map(|previous| previous + 1)
        .map_err(|_| RegistrationExhausted)
}

struct Subscription {
    id: u64,
    group: Option<SubscriptionGroup>,
    priority: i32,
    lifetime: Option<Weak<()>>,
    callback: Callback,
}

/// Type-directed event subscriptions. Removing a token preserves the order of the others.
#[derive(Default)]
pub struct EventBus {
    handlers: HashMap<TypeId, Vec<Subscription>>,
}

impl fmt::Debug for EventBus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventBus")
            .field("event_types", &self.handlers.len())
            .field(
                "subscriptions",
                &self.handlers.values().map(Vec::len).sum::<usize>(),
            )
            .finish()
    }
}

impl EventBus {
    /// Create an independent group for an owner's subscriptions.
    pub fn new_group(&self) -> Result<SubscriptionGroup, RegistrationExhausted> {
        next_subscription(&NEXT_GROUP).map(SubscriptionGroup)
    }

    /// Subscribe to an event type. A handler must be removed explicitly when no longer needed.
    pub fn subscribe<E: Any + Send>(
        &mut self,
        handler: impl FnMut(&mut E) + Send + Sync + 'static,
    ) -> Result<SubscriptionId, RegistrationExhausted> {
        self.subscribe_with_priority(None, 0, handler)
    }

    /// Higher priorities run first; registrations at the same priority keep their order.
    pub fn subscribe_with_priority<E: Any + Send>(
        &mut self,
        group: Option<SubscriptionGroup>,
        priority: i32,
        handler: impl FnMut(&mut E) + Send + Sync + 'static,
    ) -> Result<SubscriptionId, RegistrationExhausted> {
        self.subscribe_inner(group, priority, None, handler)
    }

    /// The handler expires when its owner drops the last strong lifetime token.
    pub fn subscribe_scoped<E: Any + Send>(
        &mut self,
        group: Option<SubscriptionGroup>,
        priority: i32,
        lifetime: Weak<()>,
        handler: impl FnMut(&mut E) + Send + Sync + 'static,
    ) -> Result<SubscriptionId, RegistrationExhausted> {
        self.subscribe_inner(group, priority, Some(lifetime), handler)
    }

    fn subscribe_inner<E: Any + Send>(
        &mut self,
        group: Option<SubscriptionGroup>,
        priority: i32,
        lifetime: Option<Weak<()>>,
        mut handler: impl FnMut(&mut E) + Send + Sync + 'static,
    ) -> Result<SubscriptionId, RegistrationExhausted> {
        // Repeated owner startup cannot accumulate subscriptions after previous owners stop.
        self.handlers.retain(|_, handlers| {
            handlers.retain(|handler| {
                handler
                    .lifetime
                    .as_ref()
                    .is_none_or(|life| life.strong_count() != 0)
            });
            !handlers.is_empty()
        });
        let id = next_subscription(&NEXT_SUBSCRIPTION)?;
        let event_type = TypeId::of::<E>();
        let handlers = self.handlers.entry(event_type).or_default();
        let index = handlers.partition_point(|existing| existing.priority >= priority);
        handlers.insert(
            index,
            Subscription {
                id,
                group,
                priority,
                lifetime,
                callback: Box::new(move |value| {
                    if let Some(event) = value.downcast_mut::<E>() {
                        handler(event);
                    }
                }),
            },
        );
        Ok(SubscriptionId { event_type, id })
    }

    /// Remove all subscriptions associated with a group, across event types.
    pub fn unsubscribe_group(&mut self, group: SubscriptionGroup) -> usize {
        let mut removed = 0;
        self.handlers.retain(|_, handlers| {
            let before = handlers.len();
            handlers.retain(|handler| handler.group != Some(group));
            removed += before - handlers.len();
            !handlers.is_empty()
        });
        removed
    }

    /// Remove a subscription previously created by this bus.
    pub fn unsubscribe(&mut self, token: SubscriptionId) -> bool {
        let Some(handlers) = self.handlers.get_mut(&token.event_type) else {
            return false;
        };
        let Some(index) = handlers.iter().position(|handler| handler.id == token.id) else {
            return false;
        };
        drop(handlers.remove(index));
        if handlers.is_empty() {
            self.handlers.remove(&token.event_type);
        }
        true
    }

    /// Dispatch to all handlers for this type, even if an earlier handler cancelled the event.
    /// Returns the number of handlers actually invoked. A scoped handler whose owner disappears
    /// during this dispatch is skipped rather than called after its lifetime has ended.
    pub fn dispatch<E: Any + Send>(&mut self, event: &mut E) -> usize {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::EVENT_DISPATCH);
        let Some(handlers) = self.handlers.get_mut(&TypeId::of::<E>()) else {
            return 0;
        };
        handlers.retain(|handler| {
            handler
                .lifetime
                .as_ref()
                .is_none_or(|life| life.strong_count() != 0)
        });
        let mut invoked = 0;
        for handler in handlers.iter_mut() {
            if handler
                .lifetime
                .as_ref()
                .is_some_and(|life| life.strong_count() == 0)
            {
                continue;
            }
            (handler.callback)(event);
            invoked += 1;
        }
        invoked
    }
}

/// A Mirror connection is about to be registered after transport acceptance.
///
/// This exposes a local connection identifier only; it is not a player/authentication event.
#[derive(Debug)]
pub struct ConnectionOpening {
    connection_id: i32,
    cancelled: bool,
}

impl ConnectionOpening {
    pub fn new(connection_id: i32) -> Self {
        Self {
            connection_id,
            cancelled: false,
        }
    }

    pub fn connection_id(&self) -> i32 {
        self.connection_id
    }
}

impl Cancellable for ConnectionOpening {
    fn cancel(&mut self) {
        self.cancelled = true;
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

/// A Mirror connection was registered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConnectionOpened {
    pub connection_id: i32,
}

/// A previously registered Mirror connection was removed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConnectionClosed {
    pub connection_id: i32,
}

/// A real player was added to the session (not necessarily authenticated yet).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlayerAdded {
    pub connection_id: i32,
    pub net_id: u32,
    pub player_id: i32,
}

/// A player is ready: after authentication online, or after creation in offline mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlayerJoined {
    pub connection_id: i32,
    pub net_id: u32,
    pub player_id: i32,
}

/// A previously added real player is about to be removed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlayerLeaving {
    pub connection_id: i32,
    pub net_id: u32,
    pub player_id: i32,
}

/// Maximum replacement accepted from a plugin. This is an API safety bound, not a game constant.
pub const MAX_PLUGIN_DAMAGE: f32 = 1_000_000.0;

/// A damage attempt after server-side protection and initial modifiers, before application.
/// Connection IDs are local identifiers and must not be retained as player handles.
#[derive(Debug)]
pub struct BeforeDamage {
    victim: i32,
    attacker: Option<i32>,
    damage: f32,
    cancelled: bool,
}

impl BeforeDamage {
    pub fn new(victim: i32, attacker: Option<i32>, damage: f32) -> Self {
        Self {
            victim,
            attacker,
            damage,
            cancelled: false,
        }
    }

    pub fn victim(&self) -> i32 {
        self.victim
    }

    pub fn attacker(&self) -> Option<i32> {
        self.attacker
    }

    /// The incoming amount may be a special server sentinel; only ordinary finite,
    /// nonnegative damage can be substituted by handlers.
    pub fn damage(&self) -> f32 {
        self.damage
    }

    /// Reject invalid replacements without changing the current amount.
    pub fn set_damage(&mut self, damage: f32) -> bool {
        if !damage.is_finite() || !(0.0..=MAX_PLUGIN_DAMAGE).contains(&damage) {
            return false;
        }
        self.damage = damage;
        true
    }
}

impl Cancellable for BeforeDamage {
    fn cancel(&mut self) {
        self.cancelled = true;
    }
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn scoped_subscriptions_expire_and_do_not_accumulate_on_restarts() {
        let mut bus = EventBus::default();
        for _ in 0..128 {
            let owner = Arc::new(());
            bus.subscribe_scoped::<ConnectionOpened>(None, 0, Arc::downgrade(&owner), |_| {})
                .unwrap();
            assert_eq!(bus.dispatch(&mut ConnectionOpened { connection_id: 1 }), 1);
            drop(owner);
        }
        assert_eq!(bus.handlers.values().map(Vec::len).sum::<usize>(), 1);
        assert_eq!(bus.dispatch(&mut ConnectionOpened { connection_id: 1 }), 0);
    }
    #[test]
    fn scoped_handler_expiring_during_dispatch_is_not_invoked() {
        let mut bus = EventBus::default();
        let owner = Arc::new(());
        let weak = Arc::downgrade(&owner);
        let mut owner_slot = Some(owner);
        bus.subscribe_with_priority::<ConnectionOpened>(None, 10, move |_| {
            owner_slot.take();
        })
        .unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let scoped_calls = Arc::clone(&calls);
        bus.subscribe_scoped::<ConnectionOpened>(None, 0, weak, move |_| {
            scoped_calls.lock().unwrap().push(2);
        })
        .unwrap();
        assert_eq!(bus.dispatch(&mut ConnectionOpened { connection_id: 1 }), 1);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn handlers_run_in_order_and_cancellation_is_visible_to_later_handlers() {
        let mut bus = EventBus::default();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let first = Arc::clone(&calls);
        bus.subscribe::<ConnectionOpening>(move |event| {
            first.lock().unwrap().push(1);
            event.cancel();
        })
        .unwrap();
        let second = Arc::clone(&calls);
        bus.subscribe::<ConnectionOpening>(move |event| {
            assert!(event.is_cancelled());
            second.lock().unwrap().push(2);
        })
        .unwrap();
        let mut event = ConnectionOpening::new(4);
        assert_eq!(bus.dispatch(&mut event), 2);
        assert!(event.is_cancelled());
        assert_eq!(*calls.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn removing_a_listener_leaves_other_types_and_handlers_intact() {
        let mut bus = EventBus::default();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let called = Arc::clone(&calls);
        let removed = bus
            .subscribe::<ConnectionOpened>(move |_| called.lock().unwrap().push(1))
            .unwrap();
        let called = Arc::clone(&calls);
        bus.subscribe::<ConnectionOpened>(move |_| called.lock().unwrap().push(2))
            .unwrap();
        let called = Arc::clone(&calls);
        bus.subscribe::<ConnectionClosed>(move |_| called.lock().unwrap().push(3))
            .unwrap();
        assert!(bus.unsubscribe(removed));
        assert!(!bus.unsubscribe(removed));
        assert_eq!(bus.dispatch(&mut ConnectionOpened { connection_id: 8 }), 1);
        assert_eq!(bus.dispatch(&mut ConnectionClosed { connection_id: 8 }), 1);
        assert_eq!(*calls.lock().unwrap(), [2, 3]);
    }

    #[test]
    fn exhausted_identifiers_do_not_overwrite_existing_subscriptions() {
        let counter = AtomicU64::new(u64::MAX);
        assert_eq!(next_subscription(&counter), Err(RegistrationExhausted));
    }

    #[test]
    fn token_from_another_bus_cannot_remove_a_handler() {
        let mut first = EventBus::default();
        let mut second = EventBus::default();
        let foreign = first.subscribe::<ConnectionOpened>(|_| {}).unwrap();
        second.subscribe::<ConnectionOpened>(|_| {}).unwrap();
        assert!(!second.unsubscribe(foreign));
        assert_eq!(
            second.dispatch(&mut ConnectionOpened { connection_id: 1 }),
            1
        );
    }

    #[test]
    fn priorities_are_stable_and_group_cleanup_spans_event_types() {
        let mut bus = EventBus::default();
        let group = bus.new_group().unwrap();
        let other = bus.new_group().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        for (priority, value, owner) in
            [(0, 1, group), (5, 2, other), (5, 3, group), (-1, 4, other)]
        {
            let calls = Arc::clone(&calls);
            bus.subscribe_with_priority::<ConnectionOpened>(Some(owner), priority, move |_| {
                calls.lock().unwrap().push(value);
            })
            .unwrap();
        }
        bus.subscribe_with_priority::<ConnectionClosed>(Some(group), 0, |_| {})
            .unwrap();
        assert_eq!(bus.dispatch(&mut ConnectionOpened { connection_id: 1 }), 4);
        assert_eq!(*calls.lock().unwrap(), [2, 3, 1, 4]);
        assert_eq!(bus.unsubscribe_group(group), 3);
        assert_eq!(bus.unsubscribe_group(group), 0);
        calls.lock().unwrap().clear();
        assert_eq!(bus.dispatch(&mut ConnectionOpened { connection_id: 1 }), 2);
        assert_eq!(*calls.lock().unwrap(), [2, 4]);
        assert_eq!(bus.dispatch(&mut ConnectionClosed { connection_id: 1 }), 0);
    }
}
