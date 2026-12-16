//! Статический канал `cliprdr`: только байты MS-RDPECLIP, без буфера обмена ОС.
//!
//! Канал объявляется серверу лишь когда [`Policy`] разрешает хотя бы одно
//! направление. Пока политика выключена, канал не попадает в GCC, обработчик
//! не создаётся и ни один байт не уходит.

use std::fmt;

use ironrdp_pdu::gcc::ChannelName;
use ironrdp_svc::{SvcClientProcessor, SvcMessage, SvcProcessor};
use ptsr_model::rdp::clipboard::{self, Policy};

/// Имя канала в GCC Client Network Data: ровно семь значащих байт и NUL.
pub const CHANNEL_NAME: ChannelName = ChannelName::new(*b"cliprdr\0");

/// Обработчик клиентской стороны `cliprdr`.
pub struct Cliprdr {
    inner: clipboard::Channel,
}

impl Cliprdr {
    pub fn new(policy: Policy) -> Self {
        Self {
            inner: clipboard::Channel::new(policy),
        }
    }

    pub fn stop_text(&mut self) {
        self.inner.stop_text();
    }

    pub fn channel(&self) -> &clipboard::Channel {
        &self.inner
    }

    /// Локальный текст, который надо предложить удалённой стороне.
    pub fn offer(&mut self, text: &str) -> Result<(), clipboard::Refusal> {
        self.inner.offer(text)
    }

    /// Объявление нового локального текста уже после готовности канала.
    ///
    /// Без этих байтов сервер не узнал бы о смене содержимого: `offer` только
    /// запоминает текст, а уходит он в ответ на запрос данных, который сервер
    /// делает лишь после Format List. Пустой ответ означает «объявлять нечего».
    pub fn announce(&mut self) -> Vec<Vec<u8>> {
        self.inner.announce()
    }

    /// Текст, принятый от удалённой стороны; отдаётся один раз.
    pub fn take_incoming(&mut self) -> Option<String> {
        self.inner.take_incoming()
    }

    /// Запрос текста у удалённой стороны для локальной вставки.
    pub fn request_paste(&mut self) -> Result<SvcMessage, clipboard::Refusal> {
        let pdu = self.inner.request_text()?;
        Ok(SvcMessage::from(pdu))
    }

    pub fn policy(&self) -> Policy {
        self.inner.policy()
    }
}

impl fmt::Debug for Cliprdr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cliprdr")
            .field("policy", &self.inner.policy().describe())
            .finish_non_exhaustive()
    }
}

impl SvcProcessor for Cliprdr {
    fn channel_name(&self) -> ChannelName {
        CHANNEL_NAME
    }

    fn start(&mut self) -> ironrdp_pdu::PduResult<Vec<SvcMessage>> {
        Ok(self
            .inner
            .start()
            .into_iter()
            .map(SvcMessage::from)
            .collect())
    }

    fn process(&mut self, payload: &[u8]) -> ironrdp_pdu::PduResult<Vec<SvcMessage>> {
        Ok(self
            .inner
            .on_message(payload)
            .into_iter()
            .map(SvcMessage::from)
            .collect())
    }
}

impl SvcClientProcessor for Cliprdr {}

ironrdp_svc::impl_as_any!(Cliprdr);

#[cfg(test)]
mod tests {
    use super::*;

    fn both() -> Policy {
        Policy {
            to_remote: true,
            to_local: true,
        }
    }

    /// Достаёт точные байты PDU из ответа обработчика: без обёрток канала.
    fn bytes(message: &SvcMessage) -> Vec<u8> {
        message
            .encode_unframed_pdu()
            .expect("SvcMessage encodes its PDU")
    }

    #[test]
    fn channel_name_is_the_seven_byte_cliprdr_name() {
        let name = Cliprdr::new(both()).channel_name();
        assert_eq!(name.as_bytes(), b"cliprdr\0");
        assert_eq!(CHANNEL_NAME.as_bytes(), b"cliprdr\0");
    }

    #[test]
    fn debug_does_not_print_text_or_capabilities() {
        let mut handler = Cliprdr::new(both());
        handler.offer("секретная строка").unwrap();
        let printed = format!("{handler:?}");
        assert!(!printed.contains("секретная"), "{printed}");
        assert!(printed.contains("в обе стороны"), "{printed}");
    }

    #[test]
    fn start_sends_nothing_because_the_server_initiates() {
        // По MS-RDPECLIP §1.3.2.1 открытие канала не порождает ни одного PDU.
        let mut off = Cliprdr::new(Policy::default());
        assert!(off.start().unwrap().is_empty());

        let mut on = Cliprdr::new(both());
        assert!(on.start().unwrap().is_empty());
        assert!(on.start().unwrap().is_empty());
    }

    #[test]
    fn server_monitor_ready_is_answered_with_client_capabilities() {
        let mut handler = Cliprdr::new(both());
        let replies = handler
            .process(&[0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00])
            .unwrap();
        assert_eq!(replies.len(), 1);
        let pdu = bytes(&replies[0]);
        // msgType 0x0007, msgFlags 0, dataLen 16, count 1, pad1 0, общий набор 12.
        assert_eq!(
            pdu,
            vec![
                0x07, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 1, 0, 0, 0, 1, 0, 12, 0, 1, 0, 0,
                0, 0, 0, 0, 0
            ]
        );
        // Повторный Monitor Ready ответа не требует.
        assert!(
            handler
                .process(&[0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn stop_rdp_text_rejects_cached_and_in_flight_data() {
        let mut handler = Cliprdr::new(both());
        handler.offer("local").unwrap();
        handler.process(&clipboard::monitor_ready()).unwrap();
        let list = clipboard::format_list(&[clipboard::FORMAT_TEXT]);
        let data = clipboard::format_data_response(true, &[65, 0]);
        handler.process(&list).unwrap();
        handler.process(&data).unwrap();
        handler.process(&list).unwrap();
        assert!(handler.channel().awaiting_reply());
        handler.stop_text();
        assert!(!handler.channel().awaiting_reply());
        assert!(handler.take_incoming().is_none());
        handler.process(&data).unwrap();
        assert!(handler.take_incoming().is_none());
        assert!(handler.announce().is_empty() && handler.offer("new").is_err());
        let request = clipboard::format_data_request(clipboard::FORMAT_TEXT);
        for (msg, expected) in [
            (request, clipboard::format_data_response(false, &[])),
            (list, clipboard::format_list_response(false)),
        ] {
            let out = handler.process(&msg).unwrap();
            assert_eq!(out.len(), 1);
            assert_eq!(bytes(&out[0]), expected);
        }
    }

    #[test]
    fn local_text_goes_out_only_after_a_request() {
        let mut handler = Cliprdr::new(both());
        handler.offer("привет").unwrap();
        // Format List (0x0002) с одним форматом 13 — объявление, без тела текста.
        let format_list = [0x02, 0x00, 0x01, 0x00, 0x04, 0x00, 0x00, 0x00, 13, 0, 0, 0];
        assert_eq!(handler.process(&format_list).unwrap().len(), 1);

        let request = [0x04, 0x00, 0x01, 0x00, 0x04, 0x00, 0x00, 0x00, 13, 0, 0, 0];
        let replies = handler.process(&request).unwrap();
        assert_eq!(replies.len(), 1);
        let pdu = bytes(&replies[0]);
        // 8 байт заголовка + 12 байт UTF-16LE («привет»).
        assert_eq!(pdu[0..2], [0x05, 0x00]);
        assert_eq!(pdu[2..4], [0x01, 0x00]);
        assert_eq!(u32::from_le_bytes([pdu[4], pdu[5], pdu[6], pdu[7]]), 12);
        assert_eq!(
            ptsr_model::rdp::clipboard::text_from_utf16le(&pdu[8..], clipboard::MAX_TEXT_BYTES)
                .unwrap(),
            "привет"
        );
        // Повторный запрос того же формата снова получает тело: содержимое не расходуется.
        assert_eq!(handler.process(&request).unwrap().len(), 1);
    }

    #[test]
    fn unsupported_format_request_is_refused_with_fail_flag_and_no_body() {
        let mut handler = Cliprdr::new(both());
        handler.offer("x").unwrap();
        // 1 = CF_TEXT, не поддерживается.
        let request = [0x04, 0x00, 0x01, 0x00, 0x04, 0x00, 0x00, 0x00, 1, 0, 0, 0];
        let replies = handler.process(&request).unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            bytes(&replies[0]),
            vec![0x05, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn garbage_and_truncated_payloads_produce_no_reply_and_no_panic() {
        let mut handler = Cliprdr::new(both());
        for len in 0..8 {
            assert!(handler.process(&vec![0x04; len]).unwrap().is_empty());
        }
        assert!(
            handler
                .process(&[0x04, 0x00, 0x01, 0x00, 0x08, 0x00, 0x00, 0x00, 13, 0, 0, 0])
                .unwrap()
                .is_empty()
        );
        for byte in 0u8..=255 {
            let _ = handler.process(&[byte; 16]);
        }
        assert!(handler.take_incoming().is_none());
    }

    /// Синтетический сервер канала: тот же `SvcProcessor`, но серверная сторона.
    ///
    /// Он не знает о `clipboard::Channel`: разбирает байты общим кодеком и отвечает
    /// байтами, поэтому обмен идёт через настоящую границу SVC, а не через модель.
    #[derive(Debug)]
    struct MockPeer {
        formats: Vec<u32>,
        got_text: Option<String>,
        answer: Option<Vec<u8>>,
    }

    impl MockPeer {
        fn new(answer: Option<&str>) -> Self {
            Self {
                formats: Vec::new(),
                got_text: None,
                answer: answer
                    .map(|t| clipboard::text_to_utf16le(t, clipboard::MAX_TEXT_BYTES).unwrap()),
            }
        }

        fn on(&mut self, raw: &[u8]) -> Vec<Vec<u8>> {
            match clipboard::decode(raw) {
                // Сервер уже отправил свой Monitor Ready, повторно не отвечает.
                Ok(clipboard::Msg::MonitorReady) => Vec::new(),
                Ok(clipboard::Msg::FormatList(formats)) => {
                    self.formats = formats;
                    vec![clipboard::format_list_response(true)]
                }
                Ok(clipboard::Msg::FormatDataRequest(format)) => {
                    match (format, self.answer.as_deref()) {
                        (clipboard::FORMAT_TEXT, Some(body)) => {
                            vec![clipboard::format_data_response(true, body)]
                        }
                        _ => vec![clipboard::format_data_response(false, &[])],
                    }
                }
                Ok(clipboard::Msg::FormatDataResponse(true, data)) => {
                    self.got_text =
                        clipboard::text_from_utf16le(&data, clipboard::MAX_TEXT_BYTES).ok();
                    Vec::new()
                }
                _ => Vec::new(),
            }
        }
    }

    impl SvcProcessor for MockPeer {
        fn channel_name(&self) -> ChannelName {
            CHANNEL_NAME
        }

        fn start(&mut self) -> ironrdp_pdu::PduResult<Vec<SvcMessage>> {
            Ok(Vec::new())
        }

        fn process(&mut self, payload: &[u8]) -> ironrdp_pdu::PduResult<Vec<SvcMessage>> {
            Ok(self.on(payload).into_iter().map(SvcMessage::from).collect())
        }
    }

    impl ironrdp_svc::SvcServerProcessor for MockPeer {}

    ironrdp_svc::impl_as_any!(MockPeer);

    /// Передаёт сообщения клиента серверу и возвращает его ответы.
    fn deliver(client_messages: Vec<SvcMessage>, peer: &mut MockPeer) -> Vec<SvcMessage> {
        let mut replies = Vec::new();
        for message in client_messages {
            replies.extend(peer.process(&bytes(&message)).unwrap());
        }
        replies
    }

    #[test]
    fn synthetic_peer_exchanges_text_in_both_directions() {
        let mut client = Cliprdr::new(both());
        client.offer("привет").unwrap();
        let mut peer = MockPeer::new(Some("ответ"));

        // Сервер открывает обмен; клиент отвечает своими возможностями и
        // объявлением формата — сам он Monitor Ready не отправляет.
        let announcement = client.process(&clipboard::monitor_ready()).unwrap();
        assert_eq!(announcement.len(), 2);
        assert_eq!(
            bytes(&announcement[0]),
            clipboard::capabilities(&[clipboard::CapSet::general(clipboard::CAPS_VERSION_1, 0)])
        );
        let to_client = deliver(announcement, &mut peer);
        assert_eq!(peer.formats, vec![clipboard::FORMAT_TEXT]);
        assert_eq!(to_client.len(), 1);
        assert!(client.process(&bytes(&to_client[0])).unwrap().is_empty());

        // Сервер запрашивает текст — клиент отдаёт ровно один ответ с телом.
        let answers = client
            .process(&clipboard::format_data_request(clipboard::FORMAT_TEXT))
            .unwrap();
        assert_eq!(answers.len(), 1);
        assert!(deliver(answers, &mut peer).is_empty());
        assert_eq!(peer.got_text.as_deref(), Some("привет"));

        // Сервер предлагает свой текст: повторный Monitor Ready не подтверждается
        // (иначе две стороны зациклились бы), а список форматов получает ответ.
        assert!(
            client
                .process(&clipboard::monitor_ready())
                .unwrap()
                .is_empty()
        );
        // Список форматов сервера получает ответ и запрос данных: без этих байтов
        // текст удалённой стороны не пришёл бы никогда.
        let asked = client
            .process(&clipboard::format_list(&[clipboard::FORMAT_TEXT]))
            .unwrap();
        assert_eq!(asked.len(), 2);
        assert_eq!(bytes(&asked[0]), clipboard::format_list_response(true));
        assert_eq!(
            bytes(&asked[1]),
            clipboard::format_data_request(clipboard::FORMAT_TEXT)
        );
        let body = clipboard::text_to_utf16le("ответ", clipboard::MAX_TEXT_BYTES).unwrap();
        assert!(
            client
                .process(&clipboard::format_data_response(true, &body))
                .unwrap()
                .is_empty()
        );
        assert_eq!(client.take_incoming().as_deref(), Some("ответ"));
        // Принятый текст отдаётся один раз.
        assert!(client.take_incoming().is_none());
    }

    #[test]
    fn send_only_policy_refuses_the_servers_format_list_and_never_receives_text() {
        let mut client = Cliprdr::new(Policy {
            to_remote: true,
            to_local: false,
        });
        let mut peer = MockPeer::new(None);
        // Приём выключен — объявление форматов сервера получает отказ FAIL.
        let replies = client
            .process(&clipboard::format_list(&[clipboard::FORMAT_TEXT]))
            .unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(bytes(&replies[0]), clipboard::format_list_response(false));
        // Данные от сервера при выключенном приёме не принимаются.
        let body = clipboard::text_to_utf16le("секрет", clipboard::MAX_TEXT_BYTES).unwrap();
        assert!(
            client
                .process(&clipboard::format_data_response(true, &body))
                .unwrap()
                .is_empty()
        );
        assert!(client.take_incoming().is_none());
        // Наружу не ушёл ни один байт текста.
        assert!(deliver(replies, &mut peer).is_empty());
        assert!(peer.got_text.is_none());
    }

    #[test]
    fn receive_only_policy_answers_the_format_list_and_never_sends_text() {
        let mut client = Cliprdr::new(Policy {
            to_remote: false,
            to_local: true,
        });
        let mut peer = MockPeer::new(None);
        let replies = client
            .process(&clipboard::format_list(&[clipboard::FORMAT_TEXT]))
            .unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(bytes(&replies[0]), clipboard::format_list_response(true));
        let refused = client
            .process(&clipboard::format_data_request(clipboard::FORMAT_TEXT))
            .unwrap();
        assert_eq!(refused.len(), 1);
        assert_eq!(
            bytes(&refused[0]),
            clipboard::format_data_response(false, &[])
        );
        assert!(deliver(replies, &mut peer).is_empty());
        assert!(peer.got_text.is_none());
    }

    #[test]
    fn a_disabled_channel_never_sends_or_answers_a_single_byte() {
        let mut client = Cliprdr::new(Policy::default());
        assert!(client.start().unwrap().is_empty());
        let peer = MockPeer::new(Some("ответ"));
        for raw in [
            clipboard::monitor_ready(),
            clipboard::format_list(&[clipboard::FORMAT_TEXT]),
            clipboard::format_data_request(clipboard::FORMAT_TEXT),
            clipboard::format_data_response(
                true,
                &clipboard::text_to_utf16le("x", clipboard::MAX_TEXT_BYTES).unwrap(),
            ),
        ] {
            assert!(client.process(&raw).unwrap().is_empty());
        }
        assert!(client.take_incoming().is_none());
        assert!(peer.got_text.is_none());
    }

    #[test]
    fn the_exact_limit_is_sent_and_one_character_more_is_refused_up_front() {
        let mut client = Cliprdr::new(both());
        // 131 072 символа → ровно 262 144 байта UTF-16LE: это и есть предел.
        let at_limit = "x".repeat(clipboard::MAX_TEXT_BYTES / 2);
        let mut peer = MockPeer::new(None);
        assert!(client.offer(&at_limit).is_ok());
        let to_client = deliver(
            client.process(&clipboard::monitor_ready()).unwrap(),
            &mut peer,
        );
        assert_eq!(to_client.len(), 1);
        let answers = client
            .process(&clipboard::format_data_request(clipboard::FORMAT_TEXT))
            .unwrap();
        assert_eq!(answers.len(), 1);
        let body = bytes(&answers[0]);
        assert_eq!(
            u32::from_le_bytes([body[4], body[5], body[6], body[7]]),
            262_144
        );
        assert!(deliver(answers, &mut peer).is_empty());
        assert_eq!(peer.got_text.as_deref(), Some(at_limit.as_str()));

        // Одним символом больше — отказ ещё до выделения буфера.
        let mut strict = Cliprdr::new(both());
        assert!(
            strict
                .offer(&"y".repeat(clipboard::MAX_TEXT_BYTES / 2 + 1))
                .is_err()
        );
    }

    #[test]
    fn every_truncation_of_a_valid_pdu_is_ignored_by_the_channel() {
        let mut client = Cliprdr::new(both());
        let valid = clipboard::format_data_request(clipboard::FORMAT_TEXT);
        for len in 0..valid.len() {
            assert!(
                client.process(&valid[..len]).unwrap().is_empty(),
                "len {len}"
            );
        }
        let mut extra = valid.clone();
        extra.push(0);
        assert!(client.process(&extra).unwrap().is_empty());
    }

    #[test]
    fn server_capabilities_are_never_acknowledged_across_the_service_boundary() {
        // MS-RDPECLIP §1.3.2.1: отдельного PDU подтверждения нет, клиент
        // объявляет свои возможности только на серверный Monitor Ready.
        let server = clipboard::capabilities(&[clipboard::CapSet::general(2, 0x8)]);
        let mut handler = Cliprdr::new(both());
        assert!(handler.process(&server).unwrap().is_empty());
        assert!(handler.process(&server).unwrap().is_empty());
        let mut off = Cliprdr::new(Policy::default());
        assert!(off.process(&server).unwrap().is_empty());
    }
}
