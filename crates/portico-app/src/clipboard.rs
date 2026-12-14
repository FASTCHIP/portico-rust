//! Мост между буфером обмена ОС и каналом `cliprdr`: только текст и только то,
//! что разрешено политикой профиля.
//!
//! В тестах буфер обмена подменяется: настоящий буфер Windows не читается и не
//! пишется, иначе проверка зависела бы от чужих данных и от рабочего стола.

use portico_model::rdp::clipboard::Policy;
use std::time::{Duration, Instant};

/// Сколько ждать между чтениями локального буфера: чаще незачем, реже — заметно.
const POLL: Duration = Duration::from_millis(500);

/// Локальный буфер обмена. В продукте — буфер Windows, в тестах — подделка.
pub(crate) trait Local {
    /// Текст из буфера; `None`, если буфер пуст, недоступен или не текст.
    fn read(&mut self) -> Option<String>;
    /// Записывает текст; `false`, если запись не удалась.
    fn write(&mut self, text: &str) -> bool;
}

/// Удалённая сторона канала: то, что умеет предлагать и отдавать текст.
pub(crate) trait Peer {
    fn offer(&mut self, text: &str) -> Offered;
    fn take(&mut self) -> Option<String>;
}

/// Что произошло с предложением локального текста.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Offered {
    /// Format List ушёл в сокет.
    Sent,
    /// Канал ещё не готов: текст объявится сам при Monitor Ready.
    Queued,
    /// Политика или размер не позволили отправку.
    Refused(String),
    /// Канала нет: направление выключено или сеанс закрыт.
    Unavailable,
}

/// Переносит текст между локальным буфером и каналом по политике профиля.
pub(crate) struct Bridge {
    policy: Policy,
    /// Последний текст, который уже предложен: повторно его не объявляем.
    last: Option<String>,
    /// Последний отказ: сообщение владельцу показывается один раз.
    refusal: Option<String>,
    notice: Option<String>,
    /// Отказ записи в локальный буфер уже показан: повторять его незачем.
    write_failed: bool,
    /// Текст, положенный в локальный буфер из сеанса: обратно его не предлагаем.
    echo: Option<String>,
    next_read: Option<Instant>,
}

impl Bridge {
    pub(crate) fn new(policy: Policy) -> Self {
        Self {
            policy,
            last: None,
            refusal: None,
            notice: None,
            write_failed: false,
            echo: None,
            next_read: None,
        }
    }

    /// Забирает сообщение для владельца, если оно есть. Один раз.
    pub(crate) fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// Один шаг: принятое отдаём в буфер, локальное предлагаем удалённой стороне.
    ///
    /// Входящий текст разбирается всегда: байты уже в сеансе, и терять их из-за
    /// паузы чтения буфера нельзя. Локальный буфер читается не чаще `POLL`.
    pub(crate) fn pump(&mut self, peer: &mut impl Peer, local: &mut impl Local, now: Instant) {
        if let Some(text) = peer.take()
            && self.policy.to_local
            && !text.is_empty()
        {
            if local.write(&text) {
                // Буфер отдаст этот текст при следующем чтении: помечаем его,
                // чтобы не отправить эхо обратно в сеанс.
                self.echo = Some(text);
            } else if !self.write_failed {
                // Один отказ записи на сеанс: иначе каждое новое входящее сообщение
                // повторяло бы одно и то же владельцу.
                self.write_failed = true;
                self.notify("Не удалось записать текст из удалённого сеанса в буфер обмена.");
            }
        }
        if !self.policy.to_remote {
            return;
        }
        if self.next_read.is_some_and(|at| now < at) {
            return;
        }
        self.next_read = Some(now + POLL);
        let Some(text) = local.read() else {
            return;
        };
        if text.is_empty() || self.last.as_deref() == Some(text.as_str()) {
            return;
        }
        if self.echo.as_deref() == Some(text.as_str()) {
            // Текст пришёл из сеанса: обратно его не предлагаем, иначе сервер
            // получает собственный буфер эхом.
            return;
        }
        match peer.offer(&text) {
            Offered::Sent | Offered::Queued => {
                self.last = Some(text);
                self.refusal = None;
            }
            Offered::Refused(reason) => {
                // Тот же текст повторно не предлагаем: сообщение уже сказано.
                self.last = Some(text);
                if self.refusal.as_deref() != Some(reason.as_str()) {
                    self.notify(&format!(
                        "Текст из буфера обмена не отправлен в удалённый сеанс: {reason}."
                    ));
                    self.refusal = Some(reason);
                }
            }
            Offered::Unavailable => {}
        }
    }

    fn notify(&mut self, text: &str) {
        if self.notice.is_none() {
            self.notice = Some(text.to_owned());
        }
    }
}

/// Настоящий буфер обмена Windows.
///
/// В тестовой сборке тот же тип ничего не читает и не пишет: проверки не должны
/// зависеть от содержимого рабочего буфера обмена.
#[derive(Default)]
pub(crate) struct System;

#[cfg(not(test))]
impl Local for System {
    fn read(&mut self) -> Option<String> {
        arboard::Clipboard::new()
            .and_then(|mut board| board.get_text())
            .ok()
    }

    fn write(&mut self, text: &str) -> bool {
        arboard::Clipboard::new()
            .and_then(|mut board| board.set_text(text.to_owned()))
            .is_ok()
    }
}

#[cfg(test)]
impl Local for System {
    fn read(&mut self) -> Option<String> {
        None
    }

    fn write(&mut self, _text: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeLocal {
        text: Option<String>,
        reads: usize,
        writes: Vec<String>,
        fails: bool,
    }

    impl Local for FakeLocal {
        fn read(&mut self) -> Option<String> {
            self.reads += 1;
            self.text.clone()
        }

        fn write(&mut self, text: &str) -> bool {
            if self.fails {
                return false;
            }
            self.writes.push(text.to_owned());
            true
        }
    }

    #[derive(Default)]
    struct FakePeer {
        offered: Vec<String>,
        answers: Vec<Offered>,
        incoming: Vec<String>,
    }

    impl Peer for FakePeer {
        fn offer(&mut self, text: &str) -> Offered {
            self.offered.push(text.to_owned());
            self.answers.pop().unwrap_or(Offered::Sent)
        }

        fn take(&mut self) -> Option<String> {
            if self.incoming.is_empty() {
                None
            } else {
                Some(self.incoming.remove(0))
            }
        }
    }

    fn both() -> Policy {
        Policy {
            to_remote: true,
            to_local: true,
        }
    }

    fn off() -> Policy {
        Policy {
            to_remote: false,
            to_local: false,
        }
    }

    fn at(ms: u64) -> Instant {
        Instant::now() + Duration::from_millis(ms)
    }

    #[test]
    fn a_disabled_policy_reads_and_writes_nothing() {
        let mut bridge = Bridge::new(off());
        let mut local = FakeLocal {
            text: Some("секрет".to_owned()),
            ..FakeLocal::default()
        };
        let mut peer = FakePeer {
            incoming: vec!["из сеанса".to_owned()],
            ..FakePeer::default()
        };
        bridge.pump(&mut peer, &mut local, at(0));
        assert_eq!(local.reads, 0);
        assert!(peer.offered.is_empty());
        assert!(local.writes.is_empty());
        assert_eq!(bridge.take_notice(), None);
    }

    #[test]
    fn the_same_local_text_is_offered_once() {
        let mut bridge = Bridge::new(both());
        let mut local = FakeLocal {
            text: Some("строка".to_owned()),
            ..FakeLocal::default()
        };
        let mut peer = FakePeer::default();
        bridge.pump(&mut peer, &mut local, at(1000));
        bridge.pump(&mut peer, &mut local, at(2000));
        bridge.pump(&mut peer, &mut local, at(3000));
        assert_eq!(peer.offered, vec!["строка".to_owned()]);
    }

    #[test]
    fn the_read_period_is_respected() {
        let mut bridge = Bridge::new(both());
        let mut local = FakeLocal {
            text: Some("а".to_owned()),
            ..FakeLocal::default()
        };
        let mut peer = FakePeer::default();
        let start = at(0);
        bridge.pump(&mut peer, &mut local, start);
        bridge.pump(&mut peer, &mut local, start + Duration::from_millis(100));
        assert_eq!(local.reads, 1, "второе чтение раньше периода");
        bridge.pump(&mut peer, &mut local, start + POLL);
        assert_eq!(local.reads, 2);
    }

    #[test]
    fn a_new_local_text_is_offered_after_the_previous_one() {
        let mut bridge = Bridge::new(both());
        let mut local = FakeLocal {
            text: Some("первый".to_owned()),
            ..FakeLocal::default()
        };
        let mut peer = FakePeer::default();
        bridge.pump(&mut peer, &mut local, at(1000));
        local.text = Some("второй".to_owned());
        bridge.pump(&mut peer, &mut local, at(2000));
        assert_eq!(peer.offered, vec!["первый".to_owned(), "второй".to_owned()]);
    }

    #[test]
    fn an_empty_clipboard_is_not_offered() {
        let mut bridge = Bridge::new(both());
        let mut local = FakeLocal {
            text: Some(String::new()),
            ..FakeLocal::default()
        };
        let mut peer = FakePeer::default();
        bridge.pump(&mut peer, &mut local, at(1000));
        assert!(peer.offered.is_empty());
    }

    #[test]
    fn a_refusal_is_reported_once_and_not_retried_for_the_same_text() {
        let mut bridge = Bridge::new(both());
        let mut local = FakeLocal {
            text: Some("большой".to_owned()),
            ..FakeLocal::default()
        };
        let mut peer = FakePeer {
            answers: vec![Offered::Refused("текст больше лимита".to_owned())],
            ..FakePeer::default()
        };
        bridge.pump(&mut peer, &mut local, at(1000));
        let notice = bridge.take_notice().expect("отказ должен быть объяснён");
        assert!(notice.contains("текст больше лимита"), "{notice}");
        bridge.pump(&mut peer, &mut local, at(2000));
        assert_eq!(peer.offered.len(), 1, "тот же текст предложен повторно");
        assert_eq!(bridge.take_notice(), None);
    }

    #[test]
    fn incoming_text_is_written_once_and_only_when_allowed() {
        let mut bridge = Bridge::new(both());
        let mut local = FakeLocal::default();
        let mut peer = FakePeer {
            incoming: vec!["от сервера".to_owned(), "ещё".to_owned()],
            ..FakePeer::default()
        };
        bridge.pump(&mut peer, &mut local, at(0));
        bridge.pump(&mut peer, &mut local, at(100));
        assert_eq!(
            local.writes,
            vec!["от сервера".to_owned(), "ещё".to_owned()]
        );
        assert!(
            peer.offered.is_empty(),
            "входящее не должно уходить обратно"
        );
    }

    #[test]
    fn incoming_text_is_dropped_when_the_direction_is_off() {
        let mut bridge = Bridge::new(Policy {
            to_remote: true,
            to_local: false,
        });
        let mut local = FakeLocal::default();
        let mut peer = FakePeer {
            incoming: vec!["от сервера".to_owned()],
            ..FakePeer::default()
        };
        bridge.pump(&mut peer, &mut local, at(0));
        assert!(local.writes.is_empty());
        assert!(peer.take().is_none(), "текст должен быть забран из канала");
    }

    #[test]
    fn a_failing_local_write_is_reported_once() {
        let mut bridge = Bridge::new(both());
        let mut local = FakeLocal {
            fails: true,
            ..FakeLocal::default()
        };
        let mut peer = FakePeer {
            incoming: vec!["текст".to_owned(), "текст".to_owned()],
            ..FakePeer::default()
        };
        bridge.pump(&mut peer, &mut local, at(0));
        assert!(bridge.take_notice().is_some());
        bridge.pump(&mut peer, &mut local, at(100));
        assert_eq!(bridge.take_notice(), None);
    }

    #[test]
    fn an_offered_text_is_not_offered_again_after_a_refusal_of_another_text() {
        let mut bridge = Bridge::new(both());
        let mut local = FakeLocal {
            text: Some("раз".to_owned()),
            ..FakeLocal::default()
        };
        let mut peer = FakePeer {
            answers: vec![Offered::Refused("пустой текст".to_owned())],
            ..FakePeer::default()
        };
        bridge.pump(&mut peer, &mut local, at(1000));
        local.text = Some("два".to_owned());
        bridge.pump(&mut peer, &mut local, at(2000));
        assert_eq!(peer.offered, vec!["раз".to_owned(), "два".to_owned()]);
    }

    #[test]
    fn a_queued_offer_counts_as_sent_for_deduplication() {
        let mut bridge = Bridge::new(both());
        let mut local = FakeLocal {
            text: Some("до готовности".to_owned()),
            ..FakeLocal::default()
        };
        let mut peer = FakePeer {
            answers: vec![Offered::Queued],
            ..FakePeer::default()
        };
        bridge.pump(&mut peer, &mut local, at(1000));
        bridge.pump(&mut peer, &mut local, at(2000));
        assert_eq!(peer.offered, vec!["до готовности".to_owned()]);
        assert_eq!(bridge.take_notice(), None);
    }

    #[test]
    fn an_unavailable_channel_keeps_the_text_for_the_next_attempt() {
        let mut bridge = Bridge::new(both());
        let mut local = FakeLocal {
            text: Some("текст".to_owned()),
            ..FakeLocal::default()
        };
        let mut peer = FakePeer {
            answers: vec![Offered::Unavailable],
            ..FakePeer::default()
        };
        bridge.pump(&mut peer, &mut local, at(1000));
        bridge.pump(&mut peer, &mut local, at(2000));
        assert_eq!(peer.offered.len(), 2, "при отсутствии канала повторяем");
        assert_eq!(bridge.take_notice(), None);
    }

    #[test]
    fn remote_text_is_never_offered_back_to_the_remote_side() {
        // Настоящий буфер обмена отдаёт записанный текст при следующем чтении.
        // Если такой текст уйдёт обратно в канал, удалённый сеанс перезапишет
        // собственный буфер эхом, а сервер, отвечающий тем же текстом, даст
        // бесконечный обмен.
        #[derive(Default)]
        struct EchoingLocal {
            text: Option<String>,
        }

        impl Local for EchoingLocal {
            fn read(&mut self) -> Option<String> {
                self.text.clone()
            }

            fn write(&mut self, text: &str) -> bool {
                self.text = Some(text.to_owned());
                true
            }
        }

        let mut bridge = Bridge::new(both());
        let mut local = EchoingLocal::default();
        let mut peer = FakePeer {
            incoming: vec!["из сеанса".to_owned()],
            ..FakePeer::default()
        };
        bridge.pump(&mut peer, &mut local, at(0));
        bridge.pump(&mut peer, &mut local, at(1000));
        assert_eq!(local.text.as_deref(), Some("из сеанса"));
        assert!(
            peer.offered.is_empty(),
            "текст из сеанса вернулся в сеанс: {:?}",
            peer.offered
        );
        // Новый текст пользователя по-прежнему уходит.
        local.text = Some("своё".to_owned());
        bridge.pump(&mut peer, &mut local, at(2000));
        assert_eq!(peer.offered, vec!["своё".to_owned()]);
    }
}
