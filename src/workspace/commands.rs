//! Slash command suggestions for the chat composer.
use super::{ui::*, *};
use gpui_component::input::{Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp};

/// The slash command being typed at the cursor, anywhere in the draft: where
/// its `/` is and what follows it so far.
fn command_prefix(text: &str, cursor: usize) -> Option<(usize, &str)> {
    let before = text.get(..cursor)?;
    let start = before.rfind(char::is_whitespace).map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
    let prefix = before[start..].strip_prefix('/')?;
    Some((start, prefix))
}

impl Workspace {
    pub(super) fn observe_command_draft(&mut self, cx: &mut Context<Self>) {
        cx.subscribe(&self.composer, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change | InputEvent::Blur) {
                s.command_index = 0;
                s.command_scroll.set_offset(point(px(0.), px(0.)));
                s.commands_dismissed = false;
                cx.notify();
            }
        })
        .detach();
    }

    /// The agent's commands and the app's own that start with what's typed.
    fn command_matches(&self, window: &Window, cx: &App) -> Vec<(String, String)> {
        let input = self.composer.read(cx);
        if self.commands_dismissed
            || self.popup.is_some()
            || !input.is_focused(window)
        {
            return vec![];
        }
        let Some((_, prefix)) = command_prefix(input.value(), input.cursor()) else {
            return vec![];
        };
        let prefix = prefix.to_lowercase();
        let Some(thread) = self.current_thread() else { return vec![] };
        // The app's own: expanded when sent, so any agent understands them.
        let app = [(crate::canvas::COMMAND.to_string(), crate::canvas::COMMAND_SUMMARY.to_string())];
        app.into_iter()
            .filter(|(name, _)| !thread.commands.iter().any(|(n, _)| n == name))
            .chain(thread.commands.iter().cloned())
            .filter(|(name, _)| name.to_lowercase().starts_with(&prefix))
            .collect()
    }

    fn fill_command(&self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |input, cx| {
            let draft = input.value().to_string();
            // The command at the cursor: from its `/` to the end of that word.
            let cursor = input.cursor();
            let start = command_prefix(&draft, cursor).map_or(0, |(start, _)| start);
            let end = draft[cursor..].find(char::is_whitespace).map_or(draft.len(), |i| cursor + i);
            // Include the separator in the edit so the cursor lands where arguments begin.
            let separator = draft[end..].chars().next();
            let (end, separator) = match separator {
                Some(c) => (end + c.len_utf8(), c),
                None => (end, ' '),
            };
            input.replace(start..end, super::composer::Draft::plain(&format!("/{name}{separator}")), cx);
            input.focus(window, cx);
        });
    }

    fn step_command(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) {
        let count = self.command_matches(window, cx).len();
        if count != 0 {
            self.command_index = (self.command_index.min(count - 1) as isize + delta)
                .rem_euclid(count as isize) as usize;
            self.command_scroll.scroll_to_item(self.command_index);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn accept_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let matches = self.command_matches(window, cx);
        if let Some((name, _)) =
            matches.get(self.command_index.min(matches.len().saturating_sub(1)))
        {
            let name = name.clone();
            self.fill_command(&name, window, cx);
            self.commands_dismissed = true;
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn with_command_menu(
        &self,
        composer: Div,
        colors: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        // Let the composer know the commands, to show a typed one in pink.
        let names: Vec<String> = self
            .current_thread()
            .map(|t| {
                std::iter::once(crate::canvas::COMMAND.to_string())
                    .chain(t.commands.iter().map(|(n, _)| n.clone()))
                    .collect()
            })
            .unwrap_or_default();
        self.composer.update(cx, |c, _| {
            if c.commands != names {
                c.commands = names;
            }
        });
        let matches = self.command_matches(window, cx);
        if matches.is_empty() {
            return composer;
        }

        let active = self.command_index.min(matches.len() - 1);
        let menu = col()
            .id("slash-commands")
            .occlude()
            .p_1()
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(10.))
            .shadow_lg()
            .text_color(rgb(colors.text));
        let mut rows = col()
            .id("slash-command-rows")
            .max_h(px(168.))
            .overflow_y_scroll().map(own_axis)
            .track_scroll(&self.command_scroll);
        for (i, (name, description)) in matches.into_iter().enumerate() {
            let name = name.clone();
            rows = rows.child(
                row()
                    .id(("slash-command", i))
                    .h(px(28.))
                    .flex_shrink_0()
                    .px_2()
                    .gap_3()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(i == active, |row| row.bg(rgb(colors.selected)))
                    .hover(|row| row.bg(rgb(colors.popover_hover)))
                    .child(
                        div()
                            .mono_font()
                            .text_size(px(crate::theme::mono_size()))
                            .child(format!("/{name}")),
                    )
                    .child(
                        one_line(description.clone(), 18.)
                            .flex_1()
                            .min_w_0()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(colors.muted)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, window, cx| {
                            s.fill_command(&name, window, cx);
                            s.commands_dismissed = true;
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    ),
            );
        }
        composer
            .relative()
            .capture_action(cx.listener(|s, _: &MoveDown, w, cx| s.step_command(1, w, cx)))
            .capture_action(cx.listener(|s, _: &MoveUp, w, cx| s.step_command(-1, w, cx)))
            .capture_action(cx.listener(|s, action: &Enter, w, cx| {
                if !action.secondary {
                    s.accept_command(w, cx);
                }
            }))
            // Enter is bound to sending in the composer: with the menu open it picks instead.
            .capture_action(cx.listener(|s, _: &Submit, w, cx| s.accept_command(w, cx)))
            .capture_action(cx.listener(|s, _: &IndentInline, w, cx| s.accept_command(w, cx)))
            .capture_action(cx.listener(|s, _: &Escape, _, cx| {
                s.commands_dismissed = true;
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                deferred(
                    div()
                        .absolute()
                        .bottom_full()
                        .left_0()
                        .ml_2()
                        .mb_2()
                        .w_full()
                        .max_w(px(460.))
                        .child(menu.child(rows)),
                )
                .with_priority(1),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::command_prefix;

    #[test]
    fn command_prefix_checks_the_start_and_cursor() {
        assert_eq!(command_prefix("/", 1), Some((0, "")));
        assert_eq!(command_prefix("/compact argument", 3), Some((0, "co")));
        assert_eq!(command_prefix("hello /co", 9), Some((6, "co")));
        assert_eq!(command_prefix("/a /b", 5), Some((3, "b")));
        assert_eq!(command_prefix("hello co", 8), None);
        assert_eq!(command_prefix("/compact argument", 17), None);
    }
}
