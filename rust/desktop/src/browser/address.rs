use super::*;

pub(super) fn target(address: &str) -> Option<String> {
    let input = address.trim();
    if input.is_empty()
        || input.len() > store::MAX_URL
        || input.contains('\\')
        || input.chars().any(char::is_control)
    {
        return None;
    }
    let url = if let Some((scheme, rest)) = input.split_once("://")
        && !scheme.contains(['/', '?', '#'])
    {
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https")
            || rest.starts_with('/')
            || rest.split(['/', '?', '#']).next()?.contains('@')
        {
            return None;
        }
        Url::parse(input).ok()?
    } else {
        let authority = input.split(['/', '?', '#']).next()?;
        if authority.is_empty()
            || authority.contains('@')
            || authority.chars().any(char::is_whitespace)
        {
            return None;
        }
        let host = match authority.rsplit_once(':') {
            Some((host, port)) if !authority.ends_with(']') => {
                if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                host
            }
            _ => authority,
        };
        let local = host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "[::1]");
        if !local && !host.contains('.') && !host.starts_with('[') && !authority.contains(':') {
            return None;
        }
        let scheme = if local { "http" } else { "https" };
        Url::parse(&format!("{scheme}://{input}")).ok()?
    };
    (url.as_str().len() <= store::MAX_URL && permitted(url.as_str())).then(|| url.into())
}

fn search_url(address: &str) -> Option<String> {
    let query = address.trim();
    if query.is_empty()
        || query.len() > store::MAX_URL
        || query.chars().any(char::is_control)
        || query.contains("://")
        || query.starts_with(['/', '\\'])
        || query.split_whitespace().next()?.contains([':', '@'])
        || target(query).is_some()
    {
        return None;
    }
    let mut url = Url::parse("https://www.google.com/search").ok()?;
    url.query_pairs_mut().append_pair("q", query);
    (url.as_str().len() <= store::MAX_URL).then(|| url.into())
}

pub(super) struct Failure {
    pub(super) message: &'static str,
    pub(super) retry: Option<String>,
    serial: u64,
}

impl Tab {
    pub(super) fn address_failure(&mut self, message: &'static str, retry: Option<String>) {
        self.failure = Some(Failure {
            message,
            retry,
            serial: self.tracker.borrow().serial(),
        });
    }

    pub(super) fn address_notice(
        &mut self,
        ui: &mut Ui,
        guest: &mut Rect,
        idle: bool,
    ) -> Option<String> {
        if self
            .failure
            .as_ref()
            .is_some_and(|f| f.serial != self.tracker.borrow().serial())
        {
            self.failure = None;
        }
        if self.popup.active() || self.downloads.controls_active() || guest.height() < 56. {
            return None;
        }
        let search = if self.address != self.loaded {
            search_url(&self.address)
        } else {
            None
        };
        let failure = self.failure.as_ref();
        if search.is_none() && failure.is_none() {
            return None;
        }
        let rect = Rect::from_min_size(guest.min, vec2(guest.width(), 30.));
        guest.min.y = rect.max.y;
        ui.painter().rect_filled(rect, 0., PANEL);
        let mut row = sub(
            ui,
            rect.shrink2(vec2(5., 0.)),
            (
                "address-notice",
                &self.meta.id,
                &self.address,
                self.tracker.borrow().serial(),
                &search,
                failure.and_then(|f| f.retry.as_ref()),
            ),
        );
        let mut destination = None;
        let mut dismiss = false;
        row.horizontal_centered(|ui| {
            if let Some(url) = search {
                if ui
                    .add_enabled(idle, Button::new("Search the web").small())
                    .on_hover_text("Send the address field text to www.google.com")
                    .clicked()
                {
                    destination = Some(url);
                }
                ui.weak("with Google");
            } else if let Some(failure) = failure {
                dismiss = ui.small_button("×").on_hover_text("Dismiss").clicked();
                if let Some(url) = &failure.retry {
                    let unchanged = self.address == self.loaded || self.address == *url;
                    let retry = ui.add_enabled(
                        idle && !self.loading.get() && unchanged,
                        Button::new("Retry").small(),
                    );
                    let retry = if unchanged {
                        retry.on_hover_text(url)
                    } else {
                        retry.on_disabled_hover_text("The address has been edited.")
                    };
                    if retry.clicked() {
                        destination = Some(url.clone());
                    }
                }
                let message = failure
                    .retry
                    .as_ref()
                    .and_then(|target| Url::parse(target).ok())
                    .map(|url| {
                        format!(
                            "{} · {}",
                            failure.message,
                            url.origin().ascii_serialization()
                        )
                    })
                    .unwrap_or_else(|| failure.message.into());
                ui.add(Label::new(&message).truncate())
                    .on_hover_text(message);
            }
        });
        if dismiss {
            self.failure = None;
            ui.ctx().request_repaint();
        }
        destination
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_authorities_choose_http_only_for_exact_loopback_hosts() {
        for (input, expected) in [
            (
                "LocalHost:5173/a?x=1#top",
                "http://localhost:5173/a?x=1#top",
            ),
            ("127.0.0.1:3030/p", "http://127.0.0.1:3030/p"),
            ("[::1]:8000/", "http://[::1]:8000/"),
            ("https://localhost:5173", "https://localhost:5173/"),
            ("HTTP://example.invalid", "http://example.invalid/"),
            (
                "localhost.evil.invalid:123",
                "https://localhost.evil.invalid:123/",
            ),
            ("127.0.0.1.invalid/path", "https://127.0.0.1.invalid/path"),
            (
                "example.invalid?q=http://localhost",
                "https://example.invalid/?q=http://localhost",
            ),
        ] {
            assert_eq!(target(input).as_deref(), Some(expected), "{input}");
        }
        for value in [
            "localhost:65536",
            "localhost:/x",
            "localhost@other.invalid",
            "file:///etc",
            "https://user:a@localhost",
            "https://@localhost",
            "javascript:show()",
            "//localhost",
            "ftp://127.0.0.1",
            "https:///localhost",
        ] {
            assert!(target(value).is_none(), "{value}");
            assert!(search_url(value).is_none(), "{value}");
        }
    }

    #[test]
    fn text_needs_a_separate_explicit_search_and_stays_one_parameter() {
        for text in ["hello", "a & b #c + café", "one two.example"] {
            assert!(target(text).is_none());
            let url = Url::parse(&search_url(text).unwrap()).unwrap();
            assert_eq!(url.origin().ascii_serialization(), "https://www.google.com");
            assert_eq!(url.path(), "/search");
            assert_eq!(
                url.query_pairs().into_owned().collect::<Vec<_>>(),
                vec![("q".to_string(), text.to_string())]
            );
            assert!(url.fragment().is_none());
        }
        assert!(search_url(&"漢".repeat(2048)).is_none());
    }
}
