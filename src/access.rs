//! Whether the system lets this app post notifications. It is asked only when
//! the owner turns them on, never by a notification that happens to arrive.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use brayer::window::Wake;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    /// The system has not said yet.
    Unknown,
    /// The app runs in a way the system takes no notifications from: on macOS
    /// outside a bundle.
    Unavailable,
    NotAsked,
    Denied,
    Granted,
}

/// Notifications on this machine, as the settings show them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alerts {
    /// The owner wants them and the system does not stop them.
    pub on: bool,
    /// The system's prompt waits for the owner.
    pub asking: bool,
    pub permission: Permission,
}

struct Held {
    permission: Permission,
    asking: bool,
    /// What the owner chose at the prompt, until it is taken.
    answer: Option<bool>,
    changed: bool,
    wake: Wake,
}

/// The system answers on a thread of its own, so what it said waits here.
pub struct Access {
    held: Arc<Mutex<Held>>,
    /// Whether the real system is asked.
    real: bool,
}

fn lock(held: &Mutex<Held>) -> MutexGuard<'_, Held> {
    // Nothing panics while it is held.
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Access {
    pub fn system() -> Self {
        let mut access = Self::fixed(if system::available() {
            Permission::Unknown
        } else {
            Permission::Unavailable
        });
        access.real = true;
        access.refresh();
        access
    }

    /// Stands in for the system offscreen: the owner allows what was not asked
    /// before.
    pub fn fixed(permission: Permission) -> Self {
        Self {
            held: Arc::new(Mutex::new(Held {
                permission,
                asking: false,
                answer: None,
                changed: false,
                wake: Wake::default(),
            })),
            real: false,
        }
    }

    pub fn connect(&self, wake: Wake) {
        let mut held = lock(&self.held);
        if held.changed {
            wake.wake();
        }
        held.wake = wake;
    }

    pub fn permission(&self) -> Permission {
        lock(&self.held).permission
    }

    pub fn asking(&self) -> bool {
        lock(&self.held).asking
    }

    /// Whether anything changed since the last call.
    pub fn take_changed(&self) -> bool {
        std::mem::take(&mut lock(&self.held).changed)
    }

    pub fn take_answer(&self) -> Option<bool> {
        lock(&self.held).answer.take()
    }

    /// Looks again: the owner may have been to the system's settings.
    pub fn refresh(&self) {
        if !self.real || self.permission() == Permission::Unavailable {
            return;
        }
        let held = Arc::clone(&self.held);
        system::query(move |permission| {
            let mut held = lock(&held);
            if held.permission != permission {
                held.permission = permission;
                held.changed = true;
                held.wake.wake();
            }
        });
    }

    /// Asks for the permission. The system prompts only the first time and
    /// afterwards repeats what its settings say.
    pub fn ask(&self) {
        let permission = {
            let mut held = lock(&self.held);
            if held.asking || held.permission == Permission::Unavailable {
                return;
            }
            held.asking = true;
            held.permission
        };
        let held = Arc::clone(&self.held);
        let answered = move |granted: bool| {
            let mut held = lock(&held);
            held.permission = if granted {
                Permission::Granted
            } else {
                Permission::Denied
            };
            // Switched off again meanwhile, the answer turns nothing on.
            if std::mem::take(&mut held.asking) {
                held.answer = Some(granted);
            }
            held.changed = true;
            held.wake.wake();
        };
        if self.real {
            system::ask(answered);
        } else {
            answered(permission != Permission::Denied);
        }
    }

    /// Forgets that the owner is being asked.
    pub fn cancel(&self) {
        let mut held = lock(&self.held);
        held.asking = false;
        held.answer = None;
    }
}

#[cfg(target_os = "macos")]
mod system {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_foundation::{NSBundle, NSError};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNAuthorizationStatus, UNNotificationSettings,
        UNUserNotificationCenter,
    };

    use super::Permission;

    /// The notification center crashes a process without a bundle.
    pub fn available() -> bool {
        NSBundle::mainBundle().bundleIdentifier().is_some()
    }

    pub fn query(done: impl Fn(Permission) + Send + 'static) {
        let handler = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            // SAFETY: the system passes valid settings for the call.
            let status = unsafe { settings.as_ref() }.authorizationStatus();
            done(match status {
                UNAuthorizationStatus::NotDetermined => Permission::NotAsked,
                UNAuthorizationStatus::Denied => Permission::Denied,
                _ => Permission::Granted,
            });
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .getNotificationSettingsWithCompletionHandler(&handler);
    }

    pub fn ask(done: impl Fn(bool) + Send + 'static) {
        // An error comes with a refusal, and there is nothing else to do about
        // it than about that.
        let handler = RcBlock::new(move |granted: Bool, _: *mut NSError| done(granted.as_bool()));
        UNUserNotificationCenter::currentNotificationCenter()
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &handler,
            );
    }
}

/// Elsewhere nothing has to be allowed first.
#[cfg(not(target_os = "macos"))]
mod system {
    use super::Permission;

    pub fn available() -> bool {
        true
    }

    pub fn query(done: impl Fn(Permission) + Send + 'static) {
        done(Permission::Granted);
    }

    pub fn ask(done: impl Fn(bool) + Send + 'static) {
        done(true);
    }
}
