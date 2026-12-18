use lm_policy::{DavMethod, HttpClient};
use url::Url;

use crate::sync::{chunk_multiget_hrefs, conflicts_materially, diff_etags};
use crate::xml::{
    calendar_multiget_xml, parse_calendar_collections, parse_calendar_home_href, parse_etag_list,
    parse_multiget, parse_principal_href, parse_sync_collection, propfind_calendar_home_xml,
    propfind_collections_xml, propfind_etags_xml, propfind_principal_xml, resolve_href,
    sync_collection_xml,
};
use crate::{CalDavError, CalendarCollection, PutOutcome, RemoteResource, SyncDelta};

pub struct CalDavClient<'a> {
    http: &'a HttpClient,
    auth_header: Option<String>,
}

impl<'a> CalDavClient<'a> {
    pub fn new(http: &'a HttpClient, auth_header: Option<String>) -> Self {
        Self { http, auth_header }
    }

    fn build_headers<'h>(&'h self, extra: &[(&'h str, &'h str)]) -> Vec<(&'h str, &'h str)> {
        let mut headers = extra.to_vec();
        if let Some(ref auth) = self.auth_header {
            headers.push(("Authorization", auth.as_str()));
        }
        headers
    }

    fn check_status(status: u16, body: &str) -> Result<(), CalDavError> {
        if status == 401 || status == 403 {
            return Err(CalDavError::Unauthorized);
        }
        if !(200..300).contains(&status) {
            return Err(CalDavError::HttpStatus {
                code: status,
                body: body.to_string(),
            });
        }
        Ok(())
    }

    /// Resolve `.well-known/caldav` -> `current-user-principal` -> `calendar-home-set` -> `PROPFIND Depth: 1`.
    pub fn discover(&self, base_url: &str) -> Result<Vec<CalendarCollection>, CalDavError> {
        let base = Url::parse(base_url).map_err(|e| CalDavError::Url(e.to_string()))?;
        let well_known = base
            .join("/.well-known/caldav")
            .map_err(|e| CalDavError::Url(e.to_string()))?
            .to_string();

        let principal_headers =
            self.build_headers(&[("Depth", "0"), ("Content-Type", "application/xml; charset=utf-8")]);
        let resp = self.http.dav_request(
            DavMethod::Propfind,
            &well_known,
            &principal_headers,
            Some(propfind_principal_xml()),
        )?;
        let probe_url = if (200..300).contains(&resp.status) {
            resp
        } else {
            self.http.dav_request(
                DavMethod::Propfind,
                base_url,
                &principal_headers,
                Some(propfind_principal_xml()),
            )?
        };
        Self::check_status(probe_url.status, &probe_url.body)?;

        let principal_url = parse_principal_href(&probe_url.body)
            .map(|h| resolve_href(base_url, &h))
            .unwrap_or_else(|| base_url.to_string());

        let home_resp = self.http.dav_request(
            DavMethod::Propfind,
            &principal_url,
            &principal_headers,
            Some(propfind_calendar_home_xml()),
        )?;
        Self::check_status(home_resp.status, &home_resp.body)?;
        let home_url = parse_calendar_home_href(&home_resp.body)
            .map(|h| resolve_href(&principal_url, &h))
            .unwrap_or(principal_url);

        let col_headers =
            self.build_headers(&[("Depth", "1"), ("Content-Type", "application/xml; charset=utf-8")]);
        let col_resp = self.http.dav_request(
            DavMethod::Propfind,
            &home_url,
            &col_headers,
            Some(propfind_collections_xml()),
        )?;
        Self::check_status(col_resp.status, &col_resp.body)?;
        parse_calendar_collections(&col_resp.body, &home_url)
    }

    /// Fetch `sync-collection` delta, falling back to full ETag diff on `valid-sync-token` expiry.
    pub fn sync_collection(
        &self,
        collection_url: &str,
        sync_token: Option<&str>,
        local_etags: &[(String, String)],
    ) -> Result<SyncDelta, CalDavError> {
        let req_xml = sync_collection_xml(sync_token);
        let headers = self.build_headers(&[
            ("Depth", "1"),
            ("Content-Type", "application/xml; charset=utf-8"),
        ]);
        let resp = self.http.dav_request(
            DavMethod::Report,
            collection_url,
            &headers,
            Some(&req_xml),
        )?;

        match parse_sync_collection(&resp.body, resp.status) {
            Ok(delta) => Ok(delta),
            Err(CalDavError::SyncTokenExpired) => self.etag_diff(collection_url, local_etags),
            Err(e) => Err(e),
        }
    }

    pub fn etag_diff(
        &self,
        collection_url: &str,
        local_etags: &[(String, String)],
    ) -> Result<SyncDelta, CalDavError> {
        let headers = self.build_headers(&[
            ("Depth", "1"),
            ("Content-Type", "application/xml; charset=utf-8"),
        ]);
        let resp = self.http.dav_request(
            DavMethod::Propfind,
            collection_url,
            &headers,
            Some(propfind_etags_xml()),
        )?;
        Self::check_status(resp.status, &resp.body)?;
        let remote = parse_etag_list(&resp.body)?;
        let (to_fetch, deleted) = diff_etags(local_etags, &remote);
        let remote_map: std::collections::HashMap<String, String> = remote.into_iter().collect();
        let changed = to_fetch
            .into_iter()
            .filter_map(|href| remote_map.get(&href).map(|etag| (href, etag.clone())))
            .collect();
        Ok(SyncDelta {
            changed,
            deleted,
            next_sync_token: None,
        })
    }

    pub fn fetch_multiget(
        &self,
        collection_url: &str,
        hrefs: &[String],
    ) -> Result<Vec<RemoteResource>, CalDavError> {
        let mut all = Vec::new();
        let headers = self.build_headers(&[
            ("Depth", "1"),
            ("Content-Type", "application/xml; charset=utf-8"),
        ]);
        for batch in chunk_multiget_hrefs(hrefs) {
            let body = calendar_multiget_xml(batch);
            let resp = self.http.dav_request(
                DavMethod::Report,
                collection_url,
                &headers,
                Some(&body),
            )?;
            Self::check_status(resp.status, &resp.body)?;
            all.extend(parse_multiget(&resp.body)?);
        }
        Ok(all)
    }

    pub fn put_event(
        &self,
        resource_url: &str,
        ical: &str,
        etag: Option<&str>,
    ) -> Result<PutOutcome, CalDavError> {
        let headers = match etag {
            Some(e) => self.build_headers(&[
                ("Content-Type", "text/calendar; charset=utf-8"),
                ("If-Match", e),
            ]),
            None => self.build_headers(&[
                ("Content-Type", "text/calendar; charset=utf-8"),
                ("If-None-Match", "*"),
            ]),
        };
        let resp = self
            .http
            .dav_request(DavMethod::Put, resource_url, &headers, Some(ical))?;
        if resp.status == 412 {
            let get_headers = self.build_headers(&[]);
            let current =
                self.http
                    .dav_request(DavMethod::Get, resource_url, &get_headers, None)?;
            Self::check_status(current.status, &current.body)?;
            let material = conflicts_materially(ical, &current.body);
            return Ok(PutOutcome::Conflict {
                server_ical: current.body,
                server_etag: current.etag,
                material,
            });
        }
        Self::check_status(resp.status, &resp.body)?;
        if resp.status == 201 || etag.is_none() {
            Ok(PutOutcome::Created { etag: resp.etag })
        } else {
            Ok(PutOutcome::Updated { etag: resp.etag })
        }
    }

    pub fn delete_event(&self, resource_url: &str, etag: Option<&str>) -> Result<(), CalDavError> {
        let headers = match etag {
            Some(e) => self.build_headers(&[("If-Match", e)]),
            None => self.build_headers(&[]),
        };
        let resp = self
            .http
            .dav_request(DavMethod::Delete, resource_url, &headers, None)?;
        if resp.status == 404 {
            return Ok(());
        }
        Self::check_status(resp.status, &resp.body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lm_policy::{EgressMode, EgressPolicy, HostKind};
    use std::time::Duration;

    #[test]
    fn discovery_parses_collections_and_skips_vtodo_only() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:a="http://apple.com/ns/ical/">
  <d:response>
    <d:href>/dav/cal/home/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/cal/work/</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype><d:collection/><c:calendar/></d:resourcetype>
        <d:displayname>Work</d:displayname>
        <a:calendar-color>#1a73e8</a:calendar-color>
        <c:supported-calendar-component-set><c:comp name="VEVENT"/></c:supported-calendar-component-set>
        <d:current-user-privilege-set><d:privilege><d:write/></d:privilege></d:current-user-privilege-set>
        <d:sync-token>tok-1</d:sync-token>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/cal/tasks/</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype><d:collection/><c:calendar/></d:resourcetype>
        <d:displayname>Tasks Only</d:displayname>
        <c:supported-calendar-component-set><c:comp name="VTODO"/></c:supported-calendar-component-set>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#;

        let cols = parse_calendar_collections(xml, "https://cal.example.test/dav/cal/home/")
            .expect("parse");
        assert_eq!(cols.len(), 1);
        assert_eq!(cols[0].display_name, "Work");
        assert_eq!(cols[0].url, "https://cal.example.test/dav/cal/work/");
        assert_eq!(cols[0].colour.as_deref(), Some("#1a73e8"));
        assert!(!cols[0].read_only);
        assert!(cols[0].supports_vevent);
        assert_eq!(cols[0].sync_token.as_deref(), Some("tok-1"));
    }

    #[test]
    fn sync_collection_parses_changes_404_deletes_and_expired_token() {
        let ok_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/dav/cal/work/a.ics</d:href>
    <d:propstat>
      <d:prop><d:getetag>"etag-2"</d:getetag></d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/cal/work/old.ics</d:href>
    <d:status>HTTP/1.1 404 Not Found</d:status>
  </d:response>
  <d:sync-token>tok-2</d:sync-token>
</d:multistatus>"#;

        let delta = parse_sync_collection(ok_xml, 207).expect("delta");
        assert_eq!(
            delta.changed,
            vec![("/dav/cal/work/a.ics".to_string(), "\"etag-2\"".to_string())]
        );
        assert_eq!(delta.deleted, vec!["/dav/cal/work/old.ics".to_string()]);
        assert_eq!(delta.next_sync_token.as_deref(), Some("tok-2"));

        let expired_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:error xmlns:d="DAV:"><d:valid-sync-token/></d:error>"#;
        let err = parse_sync_collection(expired_xml, 403).expect_err("must detect expired token");
        assert_eq!(err, CalDavError::SyncTokenExpired);
    }

    #[test]
    fn etag_diff_and_50_item_multiget_chunking() {
        let local = vec![
            ("/a.ics".into(), "\"1\"".into()),
            ("/b.ics".into(), "\"2\"".into()),
            ("/gone.ics".into(), "\"9\"".into()),
        ];
        let remote = vec![
            ("/a.ics".into(), "\"1\"".into()),
            ("/b.ics".into(), "\"2b\"".into()),
            ("/new.ics".into(), "\"3\"".into()),
        ];
        let (fetch, delete) = diff_etags(&local, &remote);
        assert_eq!(fetch, vec!["/b.ics", "/new.ics"]);
        assert_eq!(delete, vec!["/gone.ics"]);

        let many: Vec<String> = (0..120).map(|i| format!("/e{i}.ics")).collect();
        let batches = chunk_multiget_hrefs(&many);
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[0].len(), 50);
        assert_eq!(batches[1].len(), 50);
        assert_eq!(batches[2].len(), 20);
    }

    #[test]
    fn conflict_detection_ignores_sequence_and_dtstamp_only_changes() {
        let local = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:u1\r\nDTSTAMP:20260901T000000Z\r\nSEQUENCE:1\r\nDTSTART:20260910T100000Z\r\nSUMMARY:Sync\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let server_noise = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:u1\r\nDTSTAMP:20260902T000000Z\r\nSEQUENCE:2\r\nDTSTART:20260910T100000Z\r\nSUMMARY:Sync\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let server_real = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:u1\r\nDTSTAMP:20260902T000000Z\r\nSEQUENCE:2\r\nDTSTART:20260910T110000Z\r\nSUMMARY:Sync\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

        assert!(!conflicts_materially(local, server_noise));
        assert!(conflicts_materially(local, server_real));
    }

    #[test]
    fn client_refuses_disallowed_caldav_host_immediately() {
        let policy = EgressPolicy::new(EgressMode::Configured)
            .with("cal.example.test", HostKind::MailOrCalendar)
            .expect("policy");
        let http = HttpClient::new(policy, Duration::from_secs(5)).expect("http");
        let client = CalDavClient::new(&http, None);
        let err = client
            .discover("https://evil.example.test/dav/")
            .expect_err("must refuse disallowed host");
        assert!(matches!(err, CalDavError::Denied(_)), "got {err:?}");
    }
}
