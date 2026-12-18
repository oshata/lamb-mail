use lm_policy::{DavMethod, HttpClient};
use url::Url;

use crate::xml::{
    addressbook_multiget_xml, parse_addressbook_home_href, parse_addressbooks, parse_multiget,
    parse_principal_href, parse_sync_collection, propfind_addressbook_home_xml,
    propfind_addressbooks_xml, propfind_principal_xml, resolve_href, sync_collection_xml,
    AddressBookCollection, RemoteVCardResource, SyncDelta,
};
use crate::{CardDavError, MULTIGET_BATCH_SIZE};

pub struct CardDavClient<'a> {
    http: &'a HttpClient,
    auth_header: Option<String>,
}

impl<'a> CardDavClient<'a> {
    pub fn new(http: &'a HttpClient, auth_header: Option<String>) -> Self {
        Self { http, auth_header }
    }

    fn build_headers<'h>(&'h self, extra: &[(&'h str, &'h str)]) -> Vec<(&'h str, &'h str)> {
        let mut h = extra.to_vec();
        if let Some(ref auth) = self.auth_header {
            h.push(("Authorization", auth.as_str()));
        }
        h
    }

    fn check_status(status: u16, body: &str) -> Result<(), CardDavError> {
        if status == 401 || status == 403 {
            return Err(CardDavError::Unauthorized);
        }
        if !(200..300).contains(&status) {
            return Err(CardDavError::HttpStatus {
                code: status,
                body: body.to_string(),
            });
        }
        Ok(())
    }

    pub fn discover(&self, base_url: &str) -> Result<Vec<AddressBookCollection>, CardDavError> {
        let base = Url::parse(base_url).map_err(|e| CardDavError::Url(e.to_string()))?;
        let well_known = base
            .join("/.well-known/carddav")
            .map_err(|e| CardDavError::Url(e.to_string()))?
            .to_string();

        let h0 = self.build_headers(&[
            ("Depth", "0"),
            ("Content-Type", "application/xml; charset=utf-8"),
        ]);
        let r = self.http.dav_request(
            DavMethod::Propfind,
            &well_known,
            &h0,
            Some(propfind_principal_xml()),
        )?;
        let probe = if (200..300).contains(&r.status) {
            r
        } else {
            self.http.dav_request(
                DavMethod::Propfind,
                base_url,
                &h0,
                Some(propfind_principal_xml()),
            )?
        };
        Self::check_status(probe.status, &probe.body)?;
        let principal_url = parse_principal_href(&probe.body)
            .map(|h| resolve_href(base_url, &h))
            .unwrap_or_else(|| base_url.to_string());

        let home_resp = self.http.dav_request(
            DavMethod::Propfind,
            &principal_url,
            &h0,
            Some(propfind_addressbook_home_xml()),
        )?;
        Self::check_status(home_resp.status, &home_resp.body)?;
        let home_url = parse_addressbook_home_href(&home_resp.body)
            .map(|h| resolve_href(&principal_url, &h))
            .unwrap_or(principal_url);

        let h1 = self.build_headers(&[
            ("Depth", "1"),
            ("Content-Type", "application/xml; charset=utf-8"),
        ]);
        let books = self.http.dav_request(
            DavMethod::Propfind,
            &home_url,
            &h1,
            Some(propfind_addressbooks_xml()),
        )?;
        Self::check_status(books.status, &books.body)?;
        parse_addressbooks(&books.body, &home_url)
    }

    pub fn sync_collection(
        &self,
        book_url: &str,
        sync_token: Option<&str>,
    ) -> Result<SyncDelta, CardDavError> {
        let headers = self.build_headers(&[
            ("Depth", "1"),
            ("Content-Type", "application/xml; charset=utf-8"),
        ]);
        let body = sync_collection_xml(sync_token);
        let resp = self
            .http
            .dav_request(DavMethod::Report, book_url, &headers, Some(&body))?;
        parse_sync_collection(&resp.body, resp.status)
    }

    pub fn fetch_multiget(
        &self,
        book_url: &str,
        hrefs: &[String],
    ) -> Result<Vec<RemoteVCardResource>, CardDavError> {
        let mut all = Vec::new();
        let headers = self.build_headers(&[
            ("Depth", "1"),
            ("Content-Type", "application/xml; charset=utf-8"),
        ]);
        for batch in hrefs.chunks(MULTIGET_BATCH_SIZE) {
            let xml = addressbook_multiget_xml(batch);
            let resp = self
                .http
                .dav_request(DavMethod::Report, book_url, &headers, Some(&xml))?;
            Self::check_status(resp.status, &resp.body)?;
            all.extend(parse_multiget(&resp.body)?);
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ranking::{rank_recipients, CandidateInput, RecipientSource};
    use crate::vcard::{build_vcard_from_fields, normalize_birthday, parse_vcard, VCardVersion};
    use lm_policy::{EgressMode, EgressPolicy, HostKind};
    use std::time::Duration;

    #[test]
    fn vcard_3_and_4_lossless_round_trip_and_bday_formats() {
        let raw_v4 = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:c-1\r\nFN:Alice Smith\r\nN:Smith;Alice;;;\r\nORG:Acme Corp\r\nTITLE:Engineer\r\nBDAY:--0514\r\nEMAIL;PREF=1:mailto:alice@example.org\r\nTEL;TYPE=WORK:+15551234\r\nX-CUSTOM-TAG:keep-me\r\nEND:VCARD\r\n";
        let card = parse_vcard(raw_v4).expect("parse v4");
        assert_eq!(card.version, VCardVersion::V4);
        assert_eq!(card.display_name.as_deref(), Some("Alice Smith"));
        assert_eq!(card.given_name.as_deref(), Some("Alice"));
        assert_eq!(card.family_name.as_deref(), Some("Smith"));
        assert_eq!(card.organization.as_deref(), Some("Acme Corp"));
        assert_eq!(card.birthday.as_deref(), Some("--05-14"));
        assert_eq!(card.emails[0].value, "alice@example.org");
        assert_eq!(card.phones[0].value, "+15551234");

        // Serialize back as 3.0 per 05 §8.1 while preserving X-CUSTOM-TAG
        let v3_text = card.to_vcard_string(VCardVersion::V3);
        assert!(v3_text.contains("VERSION:3.0"));
        assert!(v3_text.contains("X-CUSTOM-TAG:keep-me"));

        // Preserves X-CUSTOM-TAG when rebuilt from edited fields
        let rebuilt = build_vcard_from_fields(
            "c-1",
            "Alice Updated",
            Some("Alice"),
            Some("Smith"),
            Some("Acme Corp"),
            None,
            Some("1990-05-14"),
            &["alice@example.org".into()],
            &[],
            Some(&v3_text),
            VCardVersion::V3,
        );
        let serialized = rebuilt.to_vcard_string(VCardVersion::V3);
        assert!(serialized.contains("FN:Alice Updated"));
        assert!(serialized.contains("X-CUSTOM-TAG:keep-me"));

        assert_eq!(
            normalize_birthday("19900514").as_deref(),
            Some("1990-05-14")
        );
        assert_eq!(
            normalize_birthday("1990-05-14").as_deref(),
            Some("1990-05-14")
        );
        assert_eq!(normalize_birthday("--0514").as_deref(), Some("--05-14"));
        assert_eq!(normalize_birthday("--05-14").as_deref(), Some("--05-14"));
    }

    #[test]
    fn carddav_discovery_and_sync_xml_parsing() {
        let books_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav">
  <d:response>
    <d:href>/dav/contacts/personal/</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype><d:collection/><card:addressbook/></d:resourcetype>
        <d:displayname>Personal</d:displayname>
        <d:current-user-privilege-set><d:privilege><d:read/></d:privilege><d:privilege><d:write/></d:privilege></d:current-user-privilege-set>
        <d:sync-token>ctok-1</d:sync-token>
        <card:supported-address-data>
          <card:address-data-type content-type="text/vcard" version="4.0"/>
        </card:supported-address-data>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let books = parse_addressbooks(books_xml, "https://card.example.test/dav/").expect("books");
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].display_name, "Personal");
        assert_eq!(books[0].preferred_vcard_version, VCardVersion::V4);
        assert!(!books[0].read_only);
    }

    #[test]
    fn autocomplete_ranking_orders_thread_then_vip_then_contact_then_prev() {
        let now = 1_700_000_000;
        let candidates = vec![
            CandidateInput {
                addr: "stale-typo@example.test".into(),
                name: None,
                organization: None,
                source: RecipientSource::PreviousRecipient,
                is_vip: false,
                in_same_thread: false,
                send_count: 1,
                last_used_utc: Some(now - 200 * 86_400),
            },
            CandidateInput {
                addr: "regular@example.test".into(),
                name: Some("Regular Contact".into()),
                organization: None,
                source: RecipientSource::Contact,
                is_vip: false,
                in_same_thread: false,
                send_count: 2,
                last_used_utc: Some(now - 10 * 86_400),
            },
            CandidateInput {
                addr: "vip@example.test".into(),
                name: Some("VIP Boss".into()),
                organization: None,
                source: RecipientSource::Contact,
                is_vip: true,
                in_same_thread: false,
                send_count: 1,
                last_used_utc: Some(now - 30 * 86_400),
            },
            CandidateInput {
                addr: "thread-peer@example.test".into(),
                name: Some("Thread Peer".into()),
                organization: None,
                source: RecipientSource::PreviousRecipient,
                is_vip: false,
                in_same_thread: true,
                send_count: 1,
                last_used_utc: Some(now - 5 * 86_400),
            },
        ];

        let ranked = rank_recipients(candidates, "", now, 10);
        let addrs: Vec<&str> = ranked.iter().map(|r| r.addr.as_str()).collect();
        assert_eq!(
            addrs,
            vec![
                "thread-peer@example.test",
                "vip@example.test",
                "regular@example.test",
                "stale-typo@example.test",
            ]
        );
    }

    #[test]
    fn carddav_client_refuses_disallowed_host() {
        let policy = EgressPolicy::new(EgressMode::LocalOnly);
        let http = HttpClient::new(policy, Duration::from_secs(5)).expect("http");
        let client = CardDavClient::new(&http, None);
        let err = client
            .discover("https://contacts.evil.test/dav/")
            .expect_err("must deny");
        assert!(matches!(err, CardDavError::Denied(_)), "got {err:?}");
        let _ = HostKind::MailOrCalendar;
    }
}
