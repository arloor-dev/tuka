use block2::RcBlock;
use gpui::{App, SharedString, SystemNotification, SystemNotificationResponse};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{Bool, ProtocolObject},
};
use objc2_foundation::{NSArray, NSBundle, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSettings, UNNotificationSound,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use std::ptr::NonNull;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

const TEST_TAG: &str = "tuka:settings:test-notification";

pub fn session_target(response: &SystemNotificationResponse) -> Option<&str> {
    let tag = response.tag.trim();
    (response.action_id.is_none() && !tag.is_empty() && tag != TEST_TAG).then_some(tag)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Checking,
    NotDetermined,
    Requesting,
    Allowed,
    Denied,
    Unbundled,
    Failed,
}

impl From<UNAuthorizationStatus> for Status {
    fn from(status: UNAuthorizationStatus) -> Self {
        match status {
            UNAuthorizationStatus::NotDetermined => Self::NotDetermined,
            UNAuthorizationStatus::Denied => Self::Denied,
            UNAuthorizationStatus::Authorized | UNAuthorizationStatus::Provisional => Self::Allowed,
            _ => Self::Failed,
        }
    }
}

fn is_bundled() -> bool {
    autoreleasepool(|_| NSBundle::mainBundle().bundleIdentifier().is_some())
}

enum NativeCommand {
    Show(SystemNotification),
    Dismiss(String),
}

struct DelegateIvars {
    sender: async_channel::Sender<SystemNotificationResponse>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements and `NotificationDelegate`
    // does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = DelegateIvars]
    struct NotificationDelegate;

    unsafe impl NSObjectProtocol for NotificationDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive_notification_response(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion_handler: &block2::DynBlock<dyn Fn()>,
        ) {
            let tag = response.notification().request().identifier().to_string();
            let action = response.actionIdentifier();
            let action_id = if &*action == unsafe { UNNotificationDefaultActionIdentifier } {
                None
            } else {
                Some(SharedString::from(action.to_string()))
            };
            let _ = self.ivars().sender.try_send(SystemNotificationResponse {
                tag: SharedString::from(tag),
                action_id,
            });
            completion_handler.call(());
        }

        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present_notification(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion_handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            // Include Sound so foreground notifications (including test notifications)
            // play the macOS default notification sound unless muted in System Settings.
            completion_handler.call((foreground_presentation_options(),));
        }
    }
);

impl NotificationDelegate {
    fn new(sender: async_channel::Sender<SystemNotificationResponse>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateIvars { sender });
        // SAFETY: `NSObject`'s `init` is its designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

fn foreground_presentation_options() -> UNNotificationPresentationOptions {
    UNNotificationPresentationOptions::Banner
        | UNNotificationPresentationOptions::List
        | UNNotificationPresentationOptions::Sound
}

fn build_notification_content(
    notification: &SystemNotification,
) -> Retained<UNMutableNotificationContent> {
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&notification.title));
    content.setBody(&NSString::from_str(&notification.body));
    content.setSound(Some(&UNNotificationSound::defaultSound()));
    content
}

struct NativeBridge {
    commands: Option<Sender<NativeCommand>>,
    // `UNUserNotificationCenter.delegate` is weak; keep the delegate alive for the app lifetime.
    _delegate: Option<Retained<NotificationDelegate>>,
}

impl NativeBridge {
    fn ensure_worker(&mut self) -> Option<&Sender<NativeCommand>> {
        if self.commands.is_none() && is_bundled() {
            let (tx, rx) = channel::<NativeCommand>();
            match std::thread::Builder::new()
                .name("tuka-notifications".into())
                .spawn(move || {
                    let center =
                        autoreleasepool(|_| UNUserNotificationCenter::currentNotificationCenter());
                    for command in rx {
                        autoreleasepool(|_| match command {
                            NativeCommand::Show(notification) => {
                                let content = build_notification_content(&notification);
                                let request =
                                    UNNotificationRequest::requestWithIdentifier_content_trigger(
                                        &NSString::from_str(&notification.tag),
                                        &content,
                                        None,
                                    );
                                let completion = RcBlock::new(|error: *mut NSError| {
                                    // SAFETY: when non-null, `error` is valid for this callback.
                                    if let Some(error) = unsafe { error.as_ref() } {
                                        tracing::warn!(
                                            error = %error.localizedDescription(),
                                            "failed to deliver macOS system notification"
                                        );
                                    }
                                });
                                center.addNotificationRequest_withCompletionHandler(
                                    &request,
                                    Some(&completion),
                                );
                            }
                            NativeCommand::Dismiss(tag) => {
                                let identifiers =
                                    NSArray::from_retained_slice(&[NSString::from_str(&tag)]);
                                center
                                    .removePendingNotificationRequestsWithIdentifiers(&identifiers);
                                center.removeDeliveredNotificationsWithIdentifiers(&identifiers);
                            }
                        });
                    }
                }) {
                Ok(_) => self.commands = Some(tx),
                Err(error) => {
                    tracing::warn!(error = %error, "failed to start macOS notification worker");
                }
            }
        }
        self.commands.as_ref()
    }

    fn install_delegate(
        &mut self,
        sender: async_channel::Sender<SystemNotificationResponse>,
    ) -> bool {
        if self._delegate.is_some() || !is_bundled() {
            return false;
        }
        let delegate = autoreleasepool(|_| {
            let delegate = NotificationDelegate::new(sender);
            UNUserNotificationCenter::currentNotificationCenter()
                .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            delegate
        });
        self._delegate = Some(delegate);
        true
    }
}

// Start the native call off the UI thread. Only the plain status crosses the callback boundary.
async fn native_status(request: bool) -> Status {
    let (tx, rx) = async_channel::bounded(1);
    autoreleasepool(|_| {
        // UserNotifications can abort in an unbundled executable, including cargo run.
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            let _ = tx.try_send(Status::Unbundled);
            return;
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        if request {
            let completion = RcBlock::new(move |granted: Bool, error: *mut NSError| {
                let status = if !error.is_null() {
                    tracing::warn!("macOS notification authorization failed");
                    Status::Failed
                } else if granted.as_bool() {
                    Status::Allowed
                } else {
                    Status::Denied
                };
                let _ = tx.try_send(status);
            });
            center.requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &completion,
            );
        } else {
            let completion = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
                // SAFETY: the center provides valid settings for the lifetime of this callback.
                let status = unsafe { settings.as_ref() }.authorizationStatus();
                let _ = tx.try_send(Status::from(status));
            });
            center.getNotificationSettingsWithCompletionHandler(&completion);
        }
    });
    rx.recv().await.unwrap_or(Status::Failed)
}

/// Lives across tray window destruction. A read in flight can be upgraded to a user
/// request, but a background event alone must never let a first prompt fire automatically.
pub struct Permission {
    pub status: Status,
    checking: bool,
    first_send_seen: bool,
    request_if_needed: bool,
    pending: Vec<SystemNotification>,
    native: NativeBridge,
}

impl Default for Permission {
    fn default() -> Self {
        Self {
            status: Status::default(),
            checking: false,
            first_send_seen: false,
            request_if_needed: false,
            pending: Vec::new(),
            native: NativeBridge {
                commands: None,
                _delegate: None,
            },
        }
    }
}

impl gpui::Global for Permission {}

impl Permission {
    fn finish(&mut self, status: Status) -> Vec<SystemNotification> {
        self.checking = false;
        self.status = status;
        if std::mem::take(&mut self.request_if_needed) && status == Status::NotDetermined {
            self.status = Status::Requesting;
            return Vec::new();
        }
        if status == Status::Allowed {
            std::mem::take(&mut self.pending)
        } else {
            self.pending.clear();
            Vec::new()
        }
    }

    fn discard(&mut self, tag: &str) {
        self.pending.retain(|item| item.tag.as_ref() != tag);
    }

    fn enqueue(&mut self, notification: SystemNotification) {
        self.discard(&notification.tag);
        self.pending.push(notification);
    }

    fn send_native(&mut self, command: NativeCommand) {
        if let Some(tx) = self.native.ensure_worker()
            && let Err(error) = tx.send(command)
        {
            tracing::warn!(error = %error, "macOS notification worker disconnected");
        }
    }
}

/// Installs the native macOS `UNUserNotificationCenterDelegate` directly (bypassing GPUI's
/// delegate, which omits `UNNotificationSound` and foreground `Sound` presentation) and
/// forwards notification clicks to `on_session`.
pub fn install_response_handler(
    cx: &mut App,
    mut on_session: impl FnMut(String, &mut App) + 'static,
) {
    let (tx, rx) = async_channel::bounded::<SystemNotificationResponse>(32);
    if !cx.default_global::<Permission>().native.install_delegate(tx) {
        return;
    }
    cx.spawn(async move |cx| {
        while let Ok(response) = rx.recv().await {
            if let Some(session_id) = session_target(&response) {
                let session_id = session_id.to_owned();
                cx.update(|cx| on_session(session_id, cx));
            }
        }
    })
    .detach();
}

pub fn on_message(cx: &mut App) {
    if cx
        .try_global::<Permission>()
        .is_some_and(|p| p.first_send_seen)
    {
        return;
    }
    cx.default_global::<Permission>().first_send_seen = true;
    request(cx);
}

pub fn request(cx: &mut App) {
    cx.default_global::<Permission>().request_if_needed = true;
    refresh(cx);
}

pub fn refresh(cx: &mut App) {
    let permission = cx.default_global::<Permission>();
    if permission.checking || permission.status == Status::Requesting {
        return;
    }
    permission.checking = true;
    run_native(false, cx);
}

fn run_native(request: bool, cx: &mut App) {
    let task = cx.background_executor().spawn(native_status(request));
    let timeout = cx
        .background_executor()
        .timer(Duration::from_secs(if request { 120 } else { 5 }));
    cx.spawn(async move |cx| {
        let status = match futures_util::future::select(task, timeout).await {
            futures_util::future::Either::Left((status, _)) => status,
            futures_util::future::Either::Right(_) => {
                tracing::warn!(request, "macOS notification permission operation timed out");
                Status::Failed
            }
        };
        cx.update(|cx| {
            let permission = cx.global_mut::<Permission>();
            let ready = permission.finish(status);
            let should_request = permission.status == Status::Requesting;
            for notification in ready {
                permission.send_native(NativeCommand::Show(notification));
            }
            if should_request {
                run_native(true, cx);
            }
        });
    })
    .detach();
}

pub fn show(notification: SystemNotification, cx: &mut App) {
    cx.default_global::<Permission>().enqueue(notification);
    refresh(cx);
}

pub fn dismiss(tag: &str, cx: &mut App) {
    let permission = cx.default_global::<Permission>();
    permission.discard(tag);
    permission.send_native(NativeCommand::Dismiss(tag.to_owned()));
}

pub fn test_notification(cx: &mut App) {
    show(
        SystemNotification {
            tag: TEST_TAG.into(),
            title: "Tuka 测试通知".into(),
            body: "你可以收到对话完成、失败和待回复提醒。".into(),
            actions: Vec::new(),
        },
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notification(tag: &'static str, body: &'static str) -> SystemNotification {
        SystemNotification {
            tag: tag.into(),
            title: "Tuka".into(),
            body: body.into(),
            actions: Vec::new(),
        }
    }

    #[test]
    fn maps_native_status_without_treating_unknown_values_as_consent() {
        for (native, expected) in [
            (UNAuthorizationStatus::NotDetermined, Status::NotDetermined),
            (UNAuthorizationStatus::Denied, Status::Denied),
            (UNAuthorizationStatus::Authorized, Status::Allowed),
            (UNAuthorizationStatus::Provisional, Status::Allowed),
            (UNAuthorizationStatus(99), Status::Failed),
        ] {
            assert_eq!(Status::from(native), expected);
        }
    }

    #[tokio::test]
    async fn native_lookup_respects_the_bundle_boundary() {
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            assert_eq!(native_status(false).await, Status::Unbundled);
            assert_eq!(native_status(true).await, Status::Unbundled);
        } else {
            // A packaged test runner can exercise the real callback without requesting access.
            let status = tokio::time::timeout(Duration::from_secs(5), native_status(false))
                .await
                .expect("macOS notification settings callback");
            eprintln!("macOS notification settings callback: {status:?}");
            assert!(matches!(
                status,
                Status::NotDetermined | Status::Allowed | Status::Denied
            ));
        }
    }

    #[test]
    fn background_event_never_prompts_or_replays_after_later_consent() {
        let mut permission = Permission::default();
        permission.enqueue(notification("s1", "finished"));
        assert!(permission.finish(Status::NotDetermined).is_empty());
        assert_eq!(permission.status, Status::NotDetermined);
        assert!(permission.finish(Status::Allowed).is_empty());
    }

    #[test]
    fn first_message_only_prompts_for_undetermined_permission() {
        for status in [
            Status::Denied,
            Status::Failed,
            Status::Unbundled,
            Status::Allowed,
        ] {
            let mut permission = Permission {
                request_if_needed: true,
                ..Default::default()
            };
            permission.enqueue(notification("s1", "finished"));
            let sent = permission.finish(status);
            assert_eq!(permission.status, status);
            assert_eq!(sent.len(), usize::from(status == Status::Allowed));
            assert!(permission.finish(Status::NotDetermined).is_empty());
            assert_eq!(permission.status, Status::NotDetermined);
        }
    }

    #[test]
    fn pending_prompt_retains_only_current_notifications_across_tray_hides() {
        let mut permission = Permission {
            checking: true,
            request_if_needed: true,
            ..Default::default()
        };
        permission.enqueue(notification("s1", "first reply"));
        assert!(permission.finish(Status::NotDetermined).is_empty());
        assert_eq!(permission.status, Status::Requesting);
        permission.enqueue(notification("s2", "question"));
        permission.enqueue(notification("s3", "question"));
        permission.discard("s2");
        permission.enqueue(notification("s3", "finished"));
        assert_eq!(
            permission.finish(Status::Allowed),
            vec![
                notification("s1", "first reply"),
                notification("s3", "finished")
            ]
        );
        assert!(permission.finish(Status::Allowed).is_empty());
    }

    #[test]
    fn declining_prompt_drops_waiting_notifications() {
        let mut permission = Permission {
            request_if_needed: true,
            ..Default::default()
        };
        permission.finish(Status::NotDetermined);
        permission.enqueue(notification("s1", "finished"));
        assert!(permission.finish(Status::Denied).is_empty());
        assert_eq!(permission.status, Status::Denied);
        assert!(permission.finish(Status::Allowed).is_empty());
    }

    #[test]
    fn only_real_session_body_clicks_navigate() {
        let mut response = SystemNotificationResponse {
            tag: TEST_TAG.into(),
            action_id: None,
        };
        assert_eq!(session_target(&response), None);
        response.tag = "s1".into();
        assert_eq!(session_target(&response), Some("s1"));
        response.action_id = Some("other".into());
        assert_eq!(session_target(&response), None);
    }

    #[test]
    fn native_notifications_attach_default_sound_and_foreground_sound_option() {
        let options = foreground_presentation_options();
        assert!(options.contains(UNNotificationPresentationOptions::Banner));
        assert!(options.contains(UNNotificationPresentationOptions::List));
        assert!(options.contains(UNNotificationPresentationOptions::Sound));

        autoreleasepool(|_| {
            let content = build_notification_content(&notification("s1", "reply ready"));
            assert_eq!(content.title().to_string(), "Tuka");
            assert_eq!(content.body().to_string(), "reply ready");
            assert!(content.sound().is_some());
        });
    }
}
