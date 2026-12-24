// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use ozma_controller_auth::jwt;

fn error(status: u16, code: &str, message: &str) -> HttpResponse {
    HttpResponse::json(status, &json!({"detail":{"code":code,"message":message}}))
}
fn conflict(code: &str) -> HttpResponse {
    error(
        409,
        code,
        "The receiver has no single active video session to control",
    )
}
fn unknown(route: &str) -> HttpResponse {
    if route == CONTROL {
        error(
            504,
            "receiver_command_outcome_unknown",
            "The receiver did not confirm the command. Check its current state before retrying.",
        )
    } else {
        error(
            504,
            "playback_outcome_unknown",
            "The receiver did not confirm playback. Check its current state before retrying.",
        )
    }
}
fn failure(route: &str) -> HttpResponse {
    error(
        502,
        "media_provider_error",
        match route {
            CONTROL => "Media control could not be completed",
            PLAY => "Media playback could not be completed",
            _ => "Granted media playback could not be completed",
        },
    )
}

struct Device<'a> {
    worker: &'a Writer,
    cx: &'a Cx,
    state: &'a mut Value,
    bound: Option<&'a Binding>,
}
impl Device<'_> {
    fn record(&self, call: Value) -> Result<()> {
        let mut log = fs::OpenOptions::new()
            .append(true)
            .open(self.worker.root.join(LOG))
            .map_err(|_| InvalidQuery)?;
        writeln!(log, "{call}").map_err(|_| InvalidQuery)
    }
    fn current(&self) -> Result<bool> {
        watches::fence(self.worker, self.cx)?;
        if let Some(b) = self.bound {
            return Ok(binding(self.worker, &b.offer)?.as_ref() == Some(b));
        }
        Ok(true)
    }
    // The media worker uses its own issuer. Probe gets a separate throwaway
    // receiver signer, without enabling the public ticket issuance route.
    fn open_params(&self, b: &Binding) -> Result<Value> {
        let ring = match &self.worker.issuer {
            Some(r) => r.clone(),
            None => Arc::new(
                JwtKeyRing::open(&KeyPaths::in_dir(&self.worker.root.join(SIGNER)))
                    .map_err(|_| InvalidQuery)?,
            ),
        };
        let now = jwt::now_secs() as i64;
        let claims = json!({"sub":USER,"principal_scope":OWNER,"scopes":["read"],"aud":jwt::MEDIA_CONTENT_AUDIENCE,"iat":now,"exp":now+300,"offer_id":b.offer,"grant_id":b.grant,"source_revision":b.revision});
        let ticket = ring
            .sign_token(&jwt::b64url(claims.to_string().as_bytes()), false)
            .map_err(|_| InvalidQuery)?;
        let file = format!(
            "{ORIGIN}/api/v1/media/offers/{}/content|Cookie=ozma_media_content%3D{ticket}",
            b.offer.replace(':', "%3A")
        );
        let public = fs::read(self.worker.root.join(RECEIVER_PUBLIC)).map_err(|_| InvalidQuery)?;
        receive(
            &file,
            public.as_slice().try_into().map_err(|_| InvalidQuery)?,
            b,
        )
    }
    fn effect(&mut self, method: &str, p: Value, route: &str) -> Result<Option<HttpResponse>> {
        let gate = self.worker.root.join("private/posts/before-command");
        if gate.exists() {
            use std::io::Read;
            let mut socket =
                std::os::unix::net::UnixStream::connect(gate).map_err(|_| InvalidQuery)?;
            socket
                .set_read_timeout(Some(LIMIT))
                .map_err(|_| InvalidQuery)?;
            socket.read_exact(&mut [0]).map_err(|_| InvalidQuery)?;
        }
        if !self.current()? {
            return Ok(Some(missing()));
        }
        self.record(json!([method, p]))?;
        if self.state["fail"] == method {
            return Ok(Some(failure(route)));
        }
        if self.state["lost"] == true && self.state["unapplied"] == true {
            return Ok(None); // One readback must resolve the unknown outcome.
        }
        match method {
            "Player.Open" => {
                self.state["players"] = json!(1);
                self.state["granted"] = json!(p["item"].get("offer").is_some());
                self.state["playing"] = p["item"].clone();
            }
            "Player.Stop" => self.state["players"] = json!(0),
            "Player.PlayPause" => self.state["speed"] = json!(u8::from(p["play"] == true)),
            "Player.Seek" => {
                let t = &p["value"]["time"];
                let n = |k: &str| t[k].as_u64().unwrap();
                self.state["position"] =
                    json!(3600 * n("hours") + 60 * n("minutes") + n("seconds"));
            }
            _ => return Err(InvalidQuery),
        }
        self.state["changed"] = json!(true);
        fs::write(self.worker.root.join(STATE), self.state.to_string())
            .map_err(|_| InvalidQuery)?;
        if self.state["lost"] == true && route == OFFER_PLAY {
            return Ok(Some(unknown(route)));
        }
        Ok(None)
    }
    fn control(&mut self, b: &Value) -> Result<HttpResponse> {
        self.record(json!(["Player.GetActivePlayers", null]))?;
        if self.state["fail"] == "Player.GetActivePlayers" {
            return Ok(failure(CONTROL));
        }
        match self.state["players"].as_u64() {
            Some(0) => return Ok(conflict("no_active_video")),
            Some(1) => (),
            _ => return Ok(conflict("ambiguous_active_video")),
        }
        self.record(json!(["Player.GetItem",{"playerid":1,"properties":["title","file"]}]))?;
        let granted = self.state["granted"] == true;
        if granted != self.bound.is_some()
            || self
                .bound
                .is_some_and(|b| self.state["active_offer"] != b.offer)
        {
            return Ok(failure(CONTROL));
        }
        let props = json!(["Player.GetProperties",{"playerid":1,"properties":["time","totaltime","speed"]}]);
        self.record(props.clone())?;
        let previous = self.state["position"].as_f64().ok_or(InvalidQuery)?;
        let action = b["action"].as_str().ok_or(InvalidQuery)?;
        let effect = match action {
            "seek" => {
                let n = b["position_seconds"].as_u64().ok_or(InvalidQuery)?;
                if n > 7200 {
                    return Ok(failure(CONTROL));
                }
                Some((
                    "Player.Seek",
                    json!({"playerid":1,"value":{"time":{"hours":n/3600,"minutes":n/60%60,"seconds":n%60}}}),
                ))
            }
            "stop" => Some(("Player.Stop", json!({"playerid":1}))),
            _ if (action == "pause") != (self.state["speed"] == 0) => Some((
                "Player.PlayPause",
                json!({"playerid":1,"play":action=="resume"}),
            )),
            _ => None,
        };
        if let Some((method, p)) = effect {
            if let Some(err) = self.effect(method, p, CONTROL)? {
                return Ok(err);
            }
        }
        let mut evidence = json!({"level":"provider_readback","provider":"kodi","provider_item_id":if granted{""}else{"7"},"media_type":if granted{"granted_offer"}else{"movie"}});
        if granted {
            evidence["offer_id"] = b["offer_id"].clone();
        }
        let status = if action == "stop" {
            self.record(json!(["Player.GetActivePlayers", null]))?;
            if self.state["players"] != 0 {
                return Ok(unknown(CONTROL));
            }
            evidence["method"] = json!("Player.GetActivePlayers");
            evidence["active_players"] = self.state["players"].clone();
            "stopped"
        } else {
            self.record(props)?;
            let confirmed = match action {
                "pause" => self.state["speed"] == 0,
                "resume" => self.state["speed"] == 1,
                _ => self.state["position"] == b["position_seconds"],
            };
            if self.state["blind"] == true || !confirmed {
                return Ok(unknown(CONTROL));
            }
            evidence["method"] = json!("Player.GetProperties");
            evidence["position_seconds"] = json!(self.state["position"].as_f64());
            evidence["speed"] = self.state["speed"].clone();
            evidence["previous_position_seconds"] = json!(previous);
            "confirmed"
        };
        Ok(HttpResponse::json(
            200,
            &json!({"ok":true,"action":action,"status":status,"evidence":evidence}),
        ))
    }
    fn play(&mut self, b: &Value, route: &str) -> Result<HttpResponse> {
        let mut movie = Value::Null;
        let resumed = self.state["resume"].as_u64().unwrap_or_default() > 0;
        let unavailable = self.state["unavailable"].clone();
        let complete = unavailable == json!([]);
        let result = |mut value: Value| {
            value["intent"] = json!("media.play");
            value["search_complete"] = json!(complete);
            value["unavailable_providers"] = unavailable.clone();
            HttpResponse::json(200, &value)
        };
        let params = if let Some(bound) = self.bound {
            self.open_params(bound)?
        } else {
            let query = b["query"].as_str().ok_or(InvalidQuery)?.trim();
            let kind = match b["kind"].as_str() {
                Some("movie") => "movie",
                Some("series" | "episode") => "series",
                _ => "auto",
            };
            self.record(json!(["search", query, kind]))?;
            let hits = self.state["hits"].as_u64().ok_or(InvalidQuery)?;
            if hits == 0 || query != "Demo" || kind == "series" {
                return Ok(if complete {
                    result(
                        json!({"ok":false,"reply":format!("I couldn't find a movie or show called '{query}' in the library.")}),
                    )
                } else {
                    result(
                        json!({"ok":false,"reply":"I couldn't complete the library search because a media provider is unavailable. Check provider health and try again.","status":"search_incomplete"}),
                    )
                });
            }
            let mut candidates=(0..hits).map(|i|{
                let id=(7+i).to_string();
                json!({"id":id,"title":"Demo","year":2020+i,"kind":"movie","source":"kodi",
                    "show_title":null,"season":null,"episode":null,
                    "evidence":{"identity":{"level":"provider_reported","provider":"kodi","provider_item_id":id}}})
            }).collect::<Vec<_>>();
            if hits > 1 {
                return Ok(result(
                    json!({"ok":false,"ambiguous":true,"candidates":candidates,"reply":format!("I found more than one movie called {query}. Which release year do you mean?")}),
                ));
            }
            movie = candidates.pop().ok_or(InvalidQuery)?;
            movie["evidence"]["selection"] = json!({"basis":"exact_title","score":1.0,"score_semantics":"normalized-title SequenceMatcher ratio, not a calibrated probability","requested_year":null});
            let mut p = json!({"item":{"movieid":7}});
            if resumed {
                p["options"] = json!({"resume":true});
            }
            p
        };
        if !self.current()? {
            return Ok(missing());
        }
        self.record(json!(["tv"]))?;
        if route == PLAY {
            self.record(json!(["Player.GetActivePlayers", null]))?;
        }
        self.record(json!(["ready"]))?;
        if route == PLAY {
            self.record(
                json!(["VideoLibrary.GetMovieDetails",{"movieid":7,"properties":["resume"]}]),
            )?;
        }
        let expected = params["item"].clone();
        if let Some(err) = self.effect("Player.Open", params, route)? {
            return Ok(err);
        }
        self.record(json!(["Player.GetActivePlayers", null]))?;
        self.record(json!(["Player.GetItem",{"playerid":1,"properties":[if route==PLAY{"title"}else{"file"}]}]))?;
        if self.state["players"] != 1 || self.state["playing"] != expected {
            return Ok(unknown(route));
        }
        if let Some(bound) = self.bound {
            return Ok(HttpResponse::json(
                200,
                &json!({"ok":true,"intent":"media.play","status":"playing","reply":"Playing the selected Ozma media offer on the lounge TV.","evidence":{"level":"provider_readback","provider":"kodi","method":"Player.GetItem","offer_id":bound.offer,"player_id":1,"criteria":["content_endpoint_path","video_player"]}}),
            ));
        }
        movie["evidence"]["playback"] = json!({"level":"provider_readback","provider":"kodi","method":"Player.GetItem","player_id":1,"provider_item_id":"7","media_type":"movie","title":"Demo","criteria":["provider_item_id","media_type"]});
        let verb = if resumed { "Resuming" } else { "Playing" };
        Ok(result(
            json!({"ok":true,"reply":format!("{verb} Demo (2020) on the lounge TV."),"item":movie,"resumed":resumed}),
        ))
    }
}

fn receive(file: &str, key: &[u8; 32], b: &Binding) -> Result<Value> {
    let (url, ticket) = file
        .split_once("|Cookie=ozma_media_content%3D")
        .ok_or(InvalidQuery)?;
    if url != "http://127.0.0.1:5055/api/v1/media/offers/offer%3Afixture%3Afx-a/content" {
        return Err(InvalidQuery);
    }
    let c = jwt::verify(
        ticket,
        key,
        Some(jwt::MEDIA_CONTENT_AUDIENCE),
        None,
        jwt::now_secs(),
    )
    .ok_or(InvalidQuery)?;
    if c.sub != USER
        || c.scopes != ["read"]
        || c.exp - c.iat.ok_or(InvalidQuery)? != 300.0
        || c.raw["principal_scope"] != OWNER
        || c.raw["offer_id"] != b.offer
        || c.raw["grant_id"] != b.grant
        || c.raw["source_revision"] != b.revision
    {
        return Err(InvalidQuery);
    }
    Ok(json!({"item":{"offer":b.offer,"revision":b.revision}}))
}

pub(super) fn run(
    worker: &Writer,
    cx: &Cx,
    state: &mut Value,
    route: &str,
    b: &Value,
    bound: Option<&Binding>,
) -> Result<HttpResponse> {
    let target = b["target"].as_str().unwrap_or_default();
    let t = target.trim().to_lowercase();
    let room = [
        "office", "bedroom", "kitchen", "study", "shed", "workshop", "bathroom", "ensuite",
        "hallway", "laundry",
    ]
    .iter()
    .any(|s| t.contains(s));
    if room
        || !t.is_empty()
            && ![
                "tv",
                "television",
                "telly",
                "lounge",
                "living",
                "kodi",
                "here",
            ]
            .iter()
            .any(|s| t.contains(s))
    {
        if route == CONTROL {
            return Ok(conflict("unsupported_target"));
        }
        let reply = if room {
            format!("I can only start video on the lounge TV/Kodi right now; not on the {target}.")
        } else {
            format!("I don't know how to play video on '{target}' yet.")
        };
        return Ok(HttpResponse::json(
            200,
            &json!({"ok":false,"intent":"media.play","reply":reply}),
        ));
    }
    let mut device = Device {
        worker,
        cx,
        state,
        bound,
    };
    if route == CONTROL {
        device.control(b)
    } else {
        device.play(b, route)
    }
}
