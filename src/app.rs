//! Main application component
//!
//! The root Relm4 component that manages the greeter UI.

use anyhow::Result;
use crate::greetd::MessageType;
use crate::accessibility;
use gtk4::prelude::*;
use gtk4::glib;
use gtk4_layer_shell::{Edge, Layer, LayerShell};
use relm4::prelude::*;
use std::path::Path;
use tracing::{debug, error, info, warn};

use crate::components::{
    login_form::{LoginForm, LoginFormInput, LoginFormOutput},
    power_menu::{PowerMenu, PowerMenuOutput},
    session_selector::{SessionSelector, SessionSelectorInput, SessionSelectorOutput},
};
use crate::config::{Config, State};
use crate::greetd::{AuthResult, Authenticator, DemoAuthenticator};
use crate::sessions::{discover_sessions, Session};

/// Application input messages
///
/// `Debug` is implemented manually: `LoginSubmit` carries the complete
/// password, and Relm4 logs input messages with `input=?message` in its
/// update spans. Deriving `Debug` would write the plaintext password
/// into the greeter log whenever debug logging is enabled.
pub enum AppInput {
    /// Login form submitted credentials
    LoginSubmit { username: String, password: String },
    /// Session was selected
    SessionSelected(Session),
    /// Power menu action
    PowerAction(PowerMenuOutput),
    /// greetd response received
    GreetdResponse(AuthResult),
    /// greetd error
    GreetdError(String),
    /// Clear error and reset
    #[allow(dead_code)]
    Reset,
}

impl std::fmt::Debug for AppInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LoginSubmit { username, .. } => f
                .debug_struct("LoginSubmit")
                .field("username", username)
                .field("password", &"[REDACTED]")
                .finish(),
            Self::SessionSelected(session) => {
                f.debug_tuple("SessionSelected").field(session).finish()
            }
            Self::PowerAction(action) => {
                f.debug_tuple("PowerAction").field(action).finish()
            }
            Self::GreetdResponse(result) => {
                f.debug_tuple("GreetdResponse").field(result).finish()
            }
            Self::GreetdError(msg) => {
                f.debug_tuple("GreetdError").field(msg).finish()
            }
            Self::Reset => write!(f, "Reset"),
        }
    }
}

/// Authentication mode (real or demo)
///
/// The demo backend is only ever constructed when demo mode was
/// explicitly requested with `--demo`. A failed greetd connection in
/// normal operation must never substitute it (see `App::init`).
enum AuthMode {
    Real(Authenticator),
    Demo(DemoAuthenticator),
}

impl AuthMode {
    /// Whether a conversation is awaiting an auth response.
    fn in_conversation(&self) -> bool {
        match self {
            AuthMode::Real(a) => a.in_conversation(),
            AuthMode::Demo(a) => a.in_conversation(),
        }
    }

    /// Begin a new conversation, cancelling any in-progress one first.
    async fn begin(&mut self, username: &str) -> Result<AuthResult> {
        match self {
            AuthMode::Real(a) => a.begin(username).await,
            AuthMode::Demo(a) => a.begin(username).await,
        }
    }

    /// Answer the pending prompt on the current conversation.
    async fn respond(&mut self, response: Option<&str>) -> Result<AuthResult> {
        match self {
            AuthMode::Real(a) => a.respond(response).await,
            AuthMode::Demo(a) => a.respond(response).await,
        }
    }

    /// Abandon the current conversation, if any.
    async fn cancel(&mut self) -> Result<()> {
        match self {
            AuthMode::Real(a) => a.cancel().await,
            AuthMode::Demo(a) => a.cancel().await,
        }
    }

    /// Start the user's session.
    async fn start_session(&mut self, cmd: &[String], env: &[String]) -> Result<()> {
        match self {
            AuthMode::Real(a) => a.start_session(cmd, env).await,
            AuthMode::Demo(a) => a.start_session(cmd, env).await,
        }
    }
}

/// Main application state
pub struct App {
    config: Config,
    demo_mode: bool,
    auth: Option<AuthMode>,
    selected_session: Option<Session>,
    #[allow(dead_code)]
    sessions: Vec<Session>,
    authenticating: bool,
    current_username: String,
    /// Type of the greetd prompt the current conversation is waiting on,
    /// or `None` when no conversation is in progress. While this is set,
    /// form submissions answer the pending prompt instead of starting a
    /// new conversation.
    pending_prompt: Option<MessageType>,

    // Child components
    login_form: Controller<LoginForm>,
    session_selector: Controller<SessionSelector>,
    power_menu: Controller<PowerMenu>,
}

#[relm4::component(pub async)]
impl AsyncComponent for App {
    type Init = (Config, bool, bool); // (config, demo_mode, no_accessibility)
    type Input = AppInput;
    type Output = ();
    type CommandOutput = AuthResult;

    view! {
        #[name = "window"]
        gtk4::ApplicationWindow {
            set_title: Some("Waygreet"),
            set_default_size: (800, 600),

            gtk4::Box {
                set_orientation: gtk4::Orientation::Vertical,
                set_vexpand: true,
                set_hexpand: true,

                // Main content area
                gtk4::Box {
                    set_orientation: gtk4::Orientation::Vertical,
                    set_vexpand: true,
                    set_hexpand: true,
                    set_valign: gtk4::Align::Center,
                    set_halign: gtk4::Align::Center,
                    set_spacing: 24,
                    set_margin_all: 32,

                    // Greeter title
                    gtk4::Label {
                        set_label: "Welcome",
                        set_css_classes: &["title-1"],
                    },

                    // Login form
                    model.login_form.widget() {},

                    // Session selector
                    model.session_selector.widget() {},
                },

                // Power menu (bottom right)
                gtk4::Box {
                    set_hexpand: true,
                    set_halign: gtk4::Align::End,
                    set_valign: gtk4::Align::End,

                    model.power_menu.widget() {},
                },
            },
        }
    }

    async fn init(
        init: Self::Init,
        root: Self::Root,
        sender: AsyncComponentSender<Self>,
    ) -> AsyncComponentParts<Self> {
        let (config, demo_mode, no_accessibility) = init;

        // Discover available sessions
        let sessions = discover_sessions(&config.sessions);
        info!("Discovered {} sessions", sessions.len());

        // Load previous state
        let state = State::load(Path::new(&config.behavior.state_file)).unwrap_or_default();

        // Initialize authentication.
        //
        // The demo backend is used ONLY when demo mode was explicitly
        // requested. Previously a failed greetd connection in normal
        // operation silently substituted DemoAuthenticator, which accepts
        // any password: a broken authentication backend was presented as
        // a working login screen, and users' real credentials appeared to
        // authenticate while no session could ever start. Now a failed
        // connection (after bounded retries) leaves `auth` empty and the
        // login form is disabled with a visible error instead.
        let mut auth_error: Option<String> = None;
        let auth = if demo_mode {
            info!("Running in demo mode");
            Some(AuthMode::Demo(DemoAuthenticator::new()))
        } else {
            let mut attempt = 0;
            loop {
                attempt += 1;
                match Authenticator::new().await {
                    Ok(auth) => break Some(AuthMode::Real(auth)),
                    Err(e) if attempt < 3 => {
                        warn!(
                            "Failed to connect to greetd (attempt {} of 3): {}",
                            attempt, e
                        );
                        glib::timeout_future(std::time::Duration::from_millis(500)).await;
                    }
                    Err(e) => {
                        error!("Failed to connect to greetd: {}", e);
                        auth_error = Some(format!(
                            "The authentication service (greetd) is unavailable: {}. \
                             Login is disabled; restart the greeter to try again.",
                            e
                        ));
                        break None;
                    }
                }
            }
        };

        // Create child components
        let login_form = LoginForm::builder()
            .launch(state.last_user.clone())
            .forward(sender.input_sender(), |msg| match msg {
                LoginFormOutput::Submit { username, password } => {
                    AppInput::LoginSubmit { username, password }
                }
            });

        let session_selector = SessionSelector::builder()
            .launch(sessions.clone())
            .forward(sender.input_sender(), |msg| match msg {
                SessionSelectorOutput::SessionSelected(session) => {
                    AppInput::SessionSelected(session)
                }
            });

        let power_menu = PowerMenu::builder()
            .launch(config.commands.clone())
            .forward(sender.input_sender(), AppInput::PowerAction);

        // Set initial session selection based on saved state
        if let Some(ref last_session) = state.last_session {
            if let Some(idx) = sessions.iter().position(|s| &s.name == last_session) {
                session_selector.emit(SessionSelectorInput::SelectByIndex(idx));
            }
        }

        // Clone accessibility config before moving config into model
        let a11y_config = config.accessibility.clone();
        let start_orca = !no_accessibility && a11y_config.start_orca;

        let model = App {
            config,
            demo_mode,
            auth,
            selected_session: sessions.first().cloned(),
            sessions,
            authenticating: false,
            current_username: state.last_user.unwrap_or_default(),
            pending_prompt: None,
            login_form,
            session_selector,
            power_menu,
        };

        let widgets = view_output!();

        // If greetd could not be reached, say so on the form and disable
        // it: no credentials should be collected while there is no real
        // backend to authenticate against.
        if let Some(err) = auth_error {
            model.login_form.emit(LoginFormInput::ShowError(err));
            model.login_form.emit(LoginFormInput::SetEnabled(false));
        }

        // Set up layer shell for fullscreen
        setup_layer_shell(&widgets.window);

        // Start Orca AFTER the window is shown on screen
        // Orca needs AT-SPI bus which GTK creates when the window is realized
        if start_orca {
            // Use an idle callback to start Orca after the main loop begins
            // This ensures the window is fully displayed and AT-SPI is ready
            glib::idle_add_local_once(move || {
                info!("Starting Orca screen reader (idle callback)");
                let config = a11y_config.clone();
                glib::spawn_future_local(async move {
                    // Delay to ensure AT-SPI bus is fully ready
                    glib::timeout_future(std::time::Duration::from_millis(1000)).await;
                    match accessibility::orca::start_orca(&config).await {
                        Ok(()) => info!("Orca screen reader started successfully"),
                        Err(e) => warn!("Failed to start Orca: {}", e),
                    }
                });
            });
        }

        AsyncComponentParts { model, widgets }
    }

    async fn update(
        &mut self,
        message: Self::Input,
        sender: AsyncComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match message {
            AppInput::LoginSubmit { username, password } => {
                // No backend (greetd connection failed at startup): never
                // accept credentials. The form is disabled in this state,
                // so this is only a defensive guard.
                if self.auth.is_none() {
                    self.login_form.emit(LoginFormInput::ShowError(
                        "The authentication service (greetd) is unavailable. \
                         Login is disabled; restart the greeter to try again."
                            .to_string(),
                    ));
                    return;
                }

                self.current_username = username.clone();
                self.authenticating = true;
                self.login_form.emit(LoginFormInput::SetEnabled(false));
                self.login_form.emit(LoginFormInput::ClearError);

                // Start (or continue) authentication
                let result = self.authenticate(&username, &password).await;

                match result {
                    Ok(auth_result) => {
                        sender.input(AppInput::GreetdResponse(auth_result));
                    }
                    Err(e) => {
                        sender.input(AppInput::GreetdError(e.to_string()));
                    }
                }
            }

            AppInput::SessionSelected(session) => {
                debug!("Session selected: {}", session.name);
                self.selected_session = Some(session);
            }

            AppInput::PowerAction(action) => {
                match action {
                    PowerMenuOutput::ActionCompleted => {
                        info!("Power action completed");
                    }
                    PowerMenuOutput::ActionFailed(msg) => {
                        error!("Power action failed: {}", msg);
                        self.login_form.emit(LoginFormInput::ShowError(msg));
                    }
                }
            }

            AppInput::GreetdResponse(result) => {
                match result {
                    AuthResult::NeedInput { message_type, message } => {
                        // The conversation is still open and greetd is
                        // waiting for another answer. Remember which kind
                        // of prompt is pending: the next form submission
                        // answers THIS prompt on THIS conversation (it
                        // must not start a new one).
                        debug!("Auth needs more input: {:?} - {}", message_type, message);
                        self.pending_prompt = Some(message_type);
                        self.login_form.emit(LoginFormInput::SetPrompt(message));
                        self.login_form.emit(LoginFormInput::SetEnabled(true));
                        self.login_form.emit(LoginFormInput::FocusPassword);
                    }

                    AuthResult::Success => {
                        info!("Authentication successful, starting session");
                        self.pending_prompt = None;

                        // Save state
                        if let Err(e) = self.save_state() {
                            warn!("Failed to save state: {}", e);
                        }

                        // Start the session
                        match self.start_session().await {
                            Ok(()) => {
                                // greetd has taken over: it schedules the
                                // user session and expects the greeter to
                                // terminate so the session can start.
                                // Returning to the event loop instead made
                                // greetd wait out a grace period and then
                                // force-kill the greeter, delaying every
                                // login. Exit promptly and cleanly.
                                info!("Session started, exiting greeter");
                                relm4::main_application().quit();
                            }
                            Err(e) => {
                                error!("Failed to start session: {}", e);
                                // Authentication succeeded but the
                                // session could not start; abandon the
                                // greetd conversation so the next attempt
                                // does not collide with it.
                                self.cancel_conversation().await;
                                self.login_form.emit(LoginFormInput::ShowError(e.to_string()));
                                self.login_form.emit(LoginFormInput::SetEnabled(true));
                                self.authenticating = false;
                            }
                        }
                    }

                    AuthResult::Failed(msg) => {
                        warn!("Authentication failed: {}", msg);
                        self.pending_prompt = None;
                        self.login_form.emit(LoginFormInput::ShowError(msg));
                        self.login_form.emit(LoginFormInput::SetEnabled(true));
                        self.authenticating = false;
                    }
                }
            }

            AppInput::GreetdError(msg) => {
                error!("greetd error: {}", msg);
                // Abandon any half-finished conversation so the next
                // attempt starts cleanly instead of failing with greetd's
                // "session already being configured".
                self.cancel_conversation().await;
                self.pending_prompt = None;
                self.login_form.emit(LoginFormInput::ShowError(msg));
                // Keep the form disabled when there is no backend at all.
                if self.auth.is_some() {
                    self.login_form.emit(LoginFormInput::SetEnabled(true));
                }
                self.authenticating = false;
            }

            AppInput::Reset => {
                self.cancel_conversation().await;
                self.pending_prompt = None;
                self.login_form.emit(LoginFormInput::Clear);
                self.login_form.emit(LoginFormInput::SetPrompt("Log In".to_string()));
                self.authenticating = false;

                // Reconnect to greetd if needed. On failure the form
                // stays disabled with an error — never a demo fallback.
                if !self.demo_mode {
                    match Authenticator::new().await {
                        Ok(auth) => {
                            self.auth = Some(AuthMode::Real(auth));
                            self.login_form.emit(LoginFormInput::SetEnabled(true));
                        }
                        Err(e) => {
                            error!("Failed to reconnect to greetd: {}", e);
                            self.auth = None;
                            self.login_form.emit(LoginFormInput::ShowError(format!(
                                "The authentication service (greetd) is unavailable: {}",
                                e
                            )));
                        }
                    }
                } else {
                    self.login_form.emit(LoginFormInput::SetEnabled(true));
                }
            }
        }
    }
}

impl App {
    /// Perform one step of authentication for a form submission.
    ///
    /// This is a small state machine over the greetd conversation:
    ///
    /// - If a conversation is already in progress (`pending_prompt` is
    ///   set), the submission answers that pending prompt with
    ///   `PostAuthMessageResponse`. Previously every submission sent
    ///   `CreateSession` again, so a second PAM prompt could never be
    ///   answered and multi-step authentication always failed.
    /// - Otherwise a new conversation is begun (`CreateSession`, via
    ///   `begin`, which first cancels any stale conversation), and the
    ///   first prompt is answered following the same rules.
    ///
    /// Prompt handling (`drive_auth`): the entered secret is sent ONLY
    /// in response to the first `Secret` prompt. `Info`/`Error` messages
    /// are acknowledged with a null response and never receive the
    /// secret (previously the password was sent for every message type).
    /// A `Visible` prompt, or a second `Secret` prompt (e.g. a one-time
    /// code), is handed back to the UI as `AuthResult::NeedInput` so the
    /// user answers it explicitly.
    async fn authenticate(&mut self, username: &str, password: &str) -> Result<AuthResult> {
        if let Some(pending) = self.pending_prompt.take() {
            // Continuation of the in-progress conversation.
            let auth = self.auth.as_mut().ok_or_else(|| {
                anyhow::anyhow!("No authenticator available")
            })?;
            let first = match pending {
                // The user typed an answer for this prompt in the form.
                MessageType::Secret | MessageType::Visible => {
                    auth.respond(Some(password)).await?
                }
                // Should not normally be pending (drive_auth answers
                // these inline), but never send the secret to them.
                MessageType::Info | MessageType::Error => {
                    auth.respond(None).await?
                }
            };
            // Any further secret prompt needs fresh user input.
            return self.drive_auth(first, None).await;
        }

        // New attempt.
        let auth = self.auth.as_mut().ok_or_else(|| {
            anyhow::anyhow!("No authenticator available")
        })?;
        let first = auth.begin(username).await?;
        self.drive_auth(first, Some(password)).await
    }

    /// Drive a greetd conversation forward from a fresh response.
    ///
    /// `secret` is the password from the form that started the attempt;
    /// it is consumed by the first `Secret` prompt and then dropped.
    /// Returns the first result that needs the user (or a final result).
    async fn drive_auth(
        &mut self,
        mut result: AuthResult,
        mut secret: Option<&str>,
    ) -> Result<AuthResult> {
        // Bound the inline exchanges so a misbehaving PAM stack cannot
        // loop the greeter forever.
        for _ in 0..8 {
            let message_type = match &result {
                AuthResult::NeedInput { message_type, .. } => message_type.clone(),
                _ => return Ok(result),
            };
            let auth = self.auth.as_mut().ok_or_else(|| {
                anyhow::anyhow!("No authenticator available")
            })?;
            match message_type {
                MessageType::Secret => match secret.take() {
                    Some(secret) => {
                        result = auth.respond(Some(secret)).await?;
                    }
                    // A further secret prompt (OTP, new PIN, …)
                    // needs fresh input from the user.
                    None => return Ok(result),
                },
                // Visible prompts ask for non-secret input; the
                // password must never be sent as their answer.
                MessageType::Visible => return Ok(result),
                // Informational and error notices are
                // acknowledged with a null response; PAM then
                // continues to the real prompt (or a result).
                MessageType::Info | MessageType::Error => {
                    result = auth.respond(None).await?;
                }
            }
        }
        Ok(result)
    }

    /// Abandon any greetd conversation state so the next attempt starts
    /// cleanly. Safe to call when no conversation is in progress: the
    /// authenticator ignores greetd's error response in that case.
    async fn cancel_conversation(&mut self) {
        if let Some(auth) = self.auth.as_mut() {
            if let Err(e) = auth.cancel().await {
                warn!("Failed to cancel greetd conversation: {}", e);
            }
        }
    }

    /// Start the selected session
    async fn start_session(&mut self) -> Result<()> {
        let session = self.selected_session.as_ref()
            .ok_or_else(|| anyhow::anyhow!("No session selected"))?;

        let cmd = session.get_command(&self.config.sessions);
        let mut env = session.get_env();

        // Add configured environment variables
        for (key, value) in &self.config.environment.vars {
            env.push(format!("{}={}", key, value));
        }

        info!("Starting session: {:?}", cmd);

        let auth = self.auth.as_mut().ok_or_else(|| {
            anyhow::anyhow!("No authenticator available")
        })?;

        auth.start_session(&cmd, &env).await
    }

    /// Save current state for next login
    fn save_state(&self) -> Result<()> {
        let state = State {
            last_user: Some(self.current_username.clone()),
            last_session: self.selected_session.as_ref().map(|s| s.name.clone()),
        };

        state.save(Path::new(&self.config.behavior.state_file))
    }
}

/// Set up GTK4 layer shell for fullscreen display
fn setup_layer_shell(window: &gtk4::ApplicationWindow) {
    // Initialize layer shell
    window.init_layer_shell();

    // Set layer (overlay for highest priority)
    window.set_layer(Layer::Overlay);

    // Anchor to all edges for fullscreen
    window.set_anchor(Edge::Top, true);
    window.set_anchor(Edge::Bottom, true);
    window.set_anchor(Edge::Left, true);
    window.set_anchor(Edge::Right, true);

    // Request exclusive keyboard input
    window.set_keyboard_mode(gtk4_layer_shell::KeyboardMode::Exclusive);

    info!("Layer shell configured");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression test for the credential-exposure finding: the Debug
    /// representation of `AppInput::LoginSubmit` must never contain the
    /// password, because Relm4 tracing formats input messages with
    /// `input=?message` and debug logging is a supported option.
    #[test]
    fn login_submit_debug_redacts_password() {
        let secret = "s3cr3t-p4ssw0rd";
        let msg = AppInput::LoginSubmit {
            username: "alice".to_string(),
            password: secret.to_string(),
        };
        let rendered = format!("{:?}", msg);
        assert!(
            !rendered.contains(secret),
            "password leaked into Debug output: {}",
            rendered
        );
        assert!(rendered.contains("alice"));
        assert!(rendered.contains("REDACTED"));
    }
}
