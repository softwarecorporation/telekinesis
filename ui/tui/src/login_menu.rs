//! OAuth login provider selector menu (crepuscularity-rendered).

use crate::providers::login_options;
use crepuscularity_tui::{Template, TemplateContext, TemplateValue};

#[derive(Default)]
pub struct LoginMenu {
    pub open: bool,
    choice: usize,
}

impl LoginMenu {
    pub fn open(&mut self) {
        self.open = true;
        self.choice = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.choice = 0;
    }

    pub fn move_choice(&mut self, delta: isize) {
        let len = login_options().count();
        if len != 0 {
            self.choice = (self.choice as isize + delta).rem_euclid(len as isize) as usize;
        }
    }

    /// Token-based selection, or None for an API-key grant such as OpenRouter.
    pub fn selected(&self) -> Option<rs_ai_oauth::OAuthProvider> {
        rs_ai_oauth::OAuthProvider::all().get(self.choice).copied()
    }

    pub fn set_template(&self, tpl: &mut Template) {
        tpl.set("login_menu_open", self.open);
        let rows: Vec<TemplateContext> = if self.open {
            login_options()
                .enumerate()
                .map(|(index, (name, display))| {
                    let mut row = TemplateContext::new();
                    row.set("id", name);
                    row.set("display", display);
                    // A saved Antigravity login is unusable, so never label it configured.
                    row.set(
                        "configured",
                        name != "antigravity" && crate::providers::provider_is_configured(name),
                    );
                    row.set("selected", index == self.choice);
                    row
                })
                .collect()
        } else {
            Vec::new()
        };
        tpl.set("login_rows", TemplateValue::List(rows));
    }
}

/// Key handling while the menu is open. `Some(msg)` after a completed login
/// attempt — caller surfaces it as a system message.
pub(crate) fn handle_key(
    app: &mut crate::app::App,
    code: crossterm::event::KeyCode,
) -> Option<String> {
    match code {
        crossterm::event::KeyCode::Enter => {
            let (name, _) = login_options().nth(app.login_menu.choice)?;
            app.login_menu.close();
            let result = crate::providers::run_login_from_tui(Some(name));
            Some(match result {
                Ok(()) => "Login complete. Restart tk to load the new provider.".to_string(),
                Err(error) => format!("Login failed: {error}"),
            })
        }
        crossterm::event::KeyCode::Esc => {
            app.login_menu.close();
            None
        }
        crossterm::event::KeyCode::Up => {
            app.login_menu.move_choice(-1);
            None
        }
        crossterm::event::KeyCode::Down => {
            app.login_menu.move_choice(1);
            None
        }
        _ => None,
    }
}
