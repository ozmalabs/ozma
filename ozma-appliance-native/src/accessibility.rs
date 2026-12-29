// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One-way, best-effort snapshots. The trusted launcher supplies the listener.
use crate::{layout::Target, Event, Model};
use serde_json::{json, Value};
use std::{
    io,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::UnixDatagram,
    },
    path::Path,
};

pub(crate) struct Host {
    socket: UnixDatagram,
    last: Vec<u8>,
}

impl Host {
    pub fn open() -> io::Result<Option<Self>> {
        std::env::var_os("OZMA_ACCESSIBILITY_SOCKET")
            .map(|p| Self::connect(Path::new(&p)))
            .transpose()
    }

    fn connect(path: &Path) -> io::Result<Self> {
        let deny = || {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "expected an owned socket in a private directory",
            )
        };
        if !path.is_absolute() || path.canonicalize()? != path {
            return Err(deny());
        }
        let parent = path.parent().ok_or_else(deny)?.symlink_metadata()?;
        let target = path.symlink_metadata()?;
        // SAFETY: geteuid takes no pointers and has no preconditions.
        let uid = unsafe { libc::geteuid() };
        if parent.uid() != uid
            || parent.mode() & 0o077 != 0
            || target.uid() != uid
            || !target.file_type().is_socket()
        {
            return Err(deny());
        }
        let socket = UnixDatagram::unbound()?;
        socket.set_nonblocking(true)?;
        socket.connect(path)?;
        Ok(Self {
            socket,
            last: vec![],
        })
    }

    pub fn publish(&mut self, m: &Model) {
        let data = snapshot(m).to_string().into_bytes();
        if data != self.last && self.socket.send(&data).is_ok() {
            self.last = data;
        }
    }
}

fn snapshot(m: &Model) -> Value {
    let Event::Display(s) = &m.event else {
        let screen = if matches!(m.event, Event::Pair(_)) {
            "pairing"
        } else {
            "unavailable"
        };
        return json!({"version":1,"screen":screen,"nodes":[]});
    };
    // Never serialize the source tree, fields, parameters, artwork, chapter
    // names, track names, status strings or pairing codes. Only static names
    // and numeric instrument readings are exposed to the local host.
    let mut result = json!({"version":1,"screen":"display","scan":m.scan_label(),"outcome":m.notice_state().map(|v|m.outcome_label(v))});
    if let Some(p) = &m.picker {
        let mut nodes = vec![];
        if let Some(rows) = p.rows(s) {
            for ((_, position, total), name) in
                rows.into_iter()
                    .zip(["Edition", "Version", "Audio", "Subtitles"])
            {
                nodes
                    .push(json!({"role":"combobox","name":name,"position":position,"total":total}));
            }
            nodes.push(json!({"role":"button","name":"Apply"}));
        }
        result["screen"] = json!("choices");
        result["focus"] = json!(p.row);
        result["nodes"] = json!(nodes);
        return result;
    }
    result["focus"] = json!(m.focus);
    result["nodes"] = Value::Array(m.cards.iter().enumerate().map(|(i,c)| {
        let role = match c.action {
            Some(Target::Adjust(_)) => "slider",
            Some(Target::Choices(_)) => "combobox",
            Some(_) => "button",
            None => "text",
        };
        let composition=&s.definition["meta"]["ozma_ir"]["composition"];
        let name = if matches!(c.action,Some(Target::Choices(_))) { "Playback options".to_owned() }
            else if c.accessible_name.is_empty() || composition.get("media").is_some() || composition.get("media_action").is_some() {format!("{role} {}", i+1)} else {c.accessible_name.clone()};
        let a=c.area;
        json!({"role":role,"name":name,"bounds":[a.x,a.y,a.w,a.h],"focusable":c.action.is_some()})
    }).collect());
    if let Some(p) = m.scalar_panel() {
        result["instrument"] = json!({"unit":if p.brightness {"percent"} else {"seconds"},"actual":p.actual,"draft":p.draft,"waiting":p.waiting});
    } else if let Some(p) = m.scrubber() {
        result["instrument"] = json!({"unit":"seconds","actual":p.live,"draft":p.draft,"waiting":p.waiting,"duration":p.duration});
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Key;

    #[test]
    fn focus_and_dismissal_do_not_disclose_bound_data() {
        let mut m = Model::default();
        let mut s = crate::load("examples/pages.json").unwrap();
        s.definition["layout"]["navigation"] = json!("spatial");
        m.update(Event::Display(s.clone()));
        assert_eq!(snapshot(&m)["nodes"][1]["name"], "Audio settings");
        assert_eq!(m.key(Key::Next), None);
        assert_eq!(m.focus, Some(1));
        m.key(Key::Ok);
        assert_eq!(m.key(Key::Previous), None);
        assert_eq!(snapshot(&m)["focus"], 1);
        s.values.insert("source".into(), json!("PRIVATE"));
        assert!(m.update(Event::Display(s)));
        assert_eq!(m.focus, Some(1));
        assert!(!snapshot(&m).to_string().contains("PRIVATE"));
        m.key(Key::Next);
        assert_eq!(m.focus, Some(0));
        m.key(Key::Back);
        assert_eq!(m.focus, Some(1));
        for event in [
            Event::Pair("PRIVATE".into()),
            Event::Status("PRIVATE".into()),
        ] {
            m.update(event);
            let data = snapshot(&m);
            assert_eq!(data["nodes"], json!([]));
            assert!(!data.to_string().contains("PRIVATE"));
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn private_socket_only_and_no_duplicate_announcements() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir_in("target").unwrap();
        let path = dir.path().canonicalize().unwrap().join("host");
        let receiver = UnixDatagram::bind(&path).unwrap();
        receiver.set_nonblocking(true).unwrap();
        let mode = |bits| {
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(bits)).unwrap()
        };
        mode(0o755);
        assert!(Host::connect(&path).is_err());
        mode(0o700);
        let mut host = Host::connect(&path).unwrap();
        let mut model = Model::default();
        model.update(Event::Display(crate::load("examples/pages.json").unwrap()));
        host.publish(&model);
        host.publish(&model);
        let mut buf = [0; 4096];
        let n = receiver.recv(&mut buf).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&buf[..n]).unwrap(),
            snapshot(&model)
        );
        assert_eq!(
            receiver.recv(&mut buf).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}
