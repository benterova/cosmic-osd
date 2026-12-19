// If the way this handles surface/window is awkward, could inform design of multi-window in iced

#![allow(clippy::single_match)]

use crate::fl;
use crate::subscriptions::polkit_agent::PolkitError;
use crate::subscriptions::polkit_agent_helper;
use cosmic::iced::event::{PlatformSpecific, wayland};
use cosmic::iced::platform_specific::shell::commands::layer_surface::{
    KeyboardInteractivity, Layer, destroy_layer_surface,
};
use cosmic::iced::runtime::platform_specific::wayland::layer_surface::SctkLayerSurfaceSettings;
use cosmic::iced::window::Id as SurfaceId;
use cosmic::iced::{self, Subscription, Task};
use cosmic::surface::action::{LiveSettings, simple_layer_shell};
use cosmic::{Element, widget};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::oneshot;

pub static POLKIT_DIALOG_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("polkit-dialog".to_string()));

#[derive(Clone, Debug)]
pub struct Params {
    pub pw_name: String,
    pub action_id: String,
    pub message: String,
    pub icon_name: Option<String>,
    pub details: HashMap<String, String>,
    pub cookie: String,
    // XXX `Clone` bound is awkward here
    pub response_sender: Arc<Mutex<Option<oneshot::Sender<Result<(), PolkitError>>>>>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Agent(polkit_agent_helper::Event),
    Authenticate,
    Cancel,
    Layer(wayland::LayerEvent),
    Password(String),
    Sent(bool),
    TogglePasswordVisibility,
}

pub struct State {
    id: SurfaceId,
    pub params: Params,
    responder: Option<polkit_agent_helper::Responder>,
    password: String,
    password_visible: bool,
    /// Latest PAM info message, such as a fingerprint prompt.
    info: Option<String>,
    /// Latest PAM error message, such as a fingerprint mismatch.
    error: Option<String>,
    password_label: String, // TODO
    echo: bool,
    pub text_input_id: iced::id::Id,
    sensitive: bool,
    retries: u32,
    // TODO: Better way to use fluent with iced?
    msg_cancel: String,
    msg_authenticate: String,
    msg_authentication_required: String,
    msg_invalid_password: String,
    msg_fingerprint_password_hint: String,
}

/// Whether a PAM info message comes from a fingerprint module. pam_fprintd's
/// prompts ("Place your finger on…", "Swipe your finger across…") all name the
/// finger.
fn is_fingerprint_message(message: &str) -> bool {
    message.to_lowercase().contains("finger")
}

impl State {
    pub fn new<T: Send + Sync + 'static>(
        id: SurfaceId,
        params: Params,
    ) -> (Self, Task<cosmic::Action<T>>) {
        let text_input_id = iced::id::Id::unique();
        let cmd = cosmic::surface::surface_task(simple_layer_shell(
            || LiveSettings::default(),
            move || SctkLayerSurfaceSettings {
                id,
                keyboard_interactivity: KeyboardInteractivity::Exclusive,
                namespace: "osd".into(),
                layer: Layer::Overlay,
                size: None,
                ..Default::default()
            },
            None::<fn() -> Element<'static, cosmic::Action<T>>>,
        ));
        (
            Self {
                id,
                params,
                responder: None,
                password: String::new(),
                password_visible: false,
                info: None,
                error: None,
                password_label: String::new(),
                echo: false,
                text_input_id,
                sensitive: true,
                retries: 0,
                msg_cancel: fl!("cancel"),
                msg_authenticate: fl!("authenticate"),
                msg_authentication_required: fl!("authentication-required"),
                msg_invalid_password: fl!("invalid-password"),
                msg_fingerprint_password_hint: fl!("fingerprint-password-hint"),
            },
            cmd,
        )
    }

    pub fn cancel<T>(self) -> Task<T> {
        self.respond(Err(PolkitError::Cancelled))
    }

    fn respond<T>(self, res: Result<(), PolkitError>) -> Task<T> {
        let sender = self.params.response_sender.lock().unwrap().take().unwrap();
        let _ = sender.send(res);
        destroy_layer_surface(self.id)
    }

    pub fn update(mut self, event: Msg) -> (Option<Self>, Task<Msg>) {
        match event {
            // XXX which layer?
            Msg::Layer(layer_event) => match layer_event {
                wayland::LayerEvent::Focused => {
                    let cmd = widget::text_input::focus(self.text_input_id.clone());
                    return (Some(self), cmd);
                }
                _ => {}
            },
            Msg::Agent(agent_msg) => match agent_msg {
                polkit_agent_helper::Event::Responder(responder) => {
                    self.responder = Some(responder);
                }
                polkit_agent_helper::Event::Failed => {
                    return (None, self.respond(Err(PolkitError::Failed)));
                }
                polkit_agent_helper::Event::Request(s, echo) => {
                    self.password_label = s;
                    self.echo = echo;
                    // A typed prompt means any fingerprint attempt has ended.
                    self.info = None;
                    let cmd = widget::text_input::focus(self.text_input_id.clone());
                    return (Some(self), cmd);
                }
                polkit_agent_helper::Event::ShowError(s) => {
                    self.error = Some(s);
                }
                polkit_agent_helper::Event::ShowInfo(s) => {
                    self.info = Some(s);
                }
                polkit_agent_helper::Event::Complete(success) => {
                    if success {
                        return (None, self.respond(Ok(())));
                    } else {
                        self.retries += 1;
                        self.info = None;
                        self.error = None;
                        self.sensitive = true;
                        self.responder = None;
                        self.password.clear();
                        let cmd = widget::text_input::focus(self.text_input_id.clone());
                        return (Some(self), cmd);
                    };
                }
            },
            Msg::Authenticate => {
                self.sensitive = false; // TODO: show spinner?
                if let Some(responder) = self.responder.clone() {
                    let password = self.password.clone();

                    return (
                        Some(self),
                        Task::perform(
                            async move { responder.response(&password).await },
                            |result| Msg::Sent(result.is_ok()),
                        ),
                    );
                }
            }
            Msg::Cancel => return (None, self.cancel()),
            Msg::Password(password) => {
                self.password = password;
            }
            Msg::TogglePasswordVisibility => {
                self.password_visible = !self.password_visible;
            }
            Msg::Sent(success) => {
                if !success {
                    self.sensitive = true;
                    self.password.clear();

                    log::error!("failed to send password");
                }
            }
        }
        (Some(self), Task::none())
    }

    pub fn view(&self) -> cosmic::Element<'_, Msg> {
        // TODO Allocates on every keypress?

        let placeholder = self.password_label.trim_end_matches(':');
        let mut password_input = if !self.echo {
            widget::secure_input(
                placeholder,
                &self.password,
                Some(Msg::TogglePasswordVisibility),
                !self.password_visible,
            )
            .id(self.text_input_id.clone())
        } else {
            widget::text_input(placeholder, &self.password).id(self.text_input_id.clone())
        };
        let mut cancel_button = widget::button::standard(&self.msg_cancel).on_press(Msg::Cancel);
        let mut authenticate_button = widget::button::suggested(&self.msg_authenticate);
        if self.sensitive {
            password_input = password_input.on_input(Msg::Password);

            if self.responder.is_some() {
                password_input = password_input.on_submit(|_| Msg::Authenticate);
                authenticate_button = authenticate_button.on_press(Msg::Authenticate);
            }
        }
        let mut right_column: Vec<cosmic::Element<_>> = Vec::with_capacity(4);
        if let Some(info) = &self.info {
            if is_fingerprint_message(info) {
                right_column.push(
                    widget::row::with_capacity(2)
                        .spacing(8)
                        .align_y(iced::Alignment::Center)
                        .push(widget::icon::from_name("auth-fingerprint-symbolic").size(24))
                        .push(widget::text::body(info))
                        .into(),
                );
                right_column
                    .push(widget::text::caption(&self.msg_fingerprint_password_hint).into());
            } else {
                right_column.push(widget::text::body(info).into());
            }
        }
        right_column.push(password_input.into());
        if let Some(error) = &self.error {
            right_column.push(
                widget::text::body(error)
                    .class(cosmic::theme::Text::Color(iced::Color::from_rgb(
                        1.0, 0.0, 0.0,
                    )))
                    .into(),
            );
        } else if self.retries > 0 {
            right_column.push(
                widget::text::body(&self.msg_invalid_password)
                    .class(cosmic::theme::Text::Color(iced::Color::from_rgb(
                        1.0, 0.0, 0.0,
                    )))
                    .into(),
            );
        } else {
            right_column.push(widget::text::body("").into())
        }
        let icon = widget::icon::from_name(
            self.params
                .icon_name
                .as_deref()
                .unwrap_or("dialog-authentication"),
        )
        .size(64);
        widget::autosize::autosize(
            widget::dialog::dialog()
                .title(&self.msg_authentication_required)
                .body(&self.params.message)
                .control(widget::column::with_children(right_column).spacing(4))
                .icon(icon)
                .primary_action(authenticate_button)
                .secondary_action(cancel_button),
            POLKIT_DIALOG_ID.clone(),
        )
        .min_width(1.)
        .min_height(1.)
        .into()
    }

    pub fn subscription(&self) -> Subscription<Msg> {
        Subscription::batch([
            iced::event::listen_with(|e, _status, _id| match e {
                iced::Event::PlatformSpecific(PlatformSpecific::Wayland(
                    wayland::Event::Layer(e, ..),
                )) => Some(Msg::Layer(e)),
                _ => None,
            }),
            polkit_agent_helper::subscription(&self.params.pw_name, &self.params.cookie)
                .map(Msg::Agent),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::is_fingerprint_message;

    #[test]
    fn detects_fprintd_prompts() {
        assert!(is_fingerprint_message(
            "Place your finger on the fingerprint reader"
        ));
        assert!(is_fingerprint_message(
            "Swipe your right index finger across Goodix MOC Fingerprint Sensor"
        ));
        assert!(!is_fingerprint_message("Password:"));
        assert!(!is_fingerprint_message("Your account is about to expire"));
    }
}
