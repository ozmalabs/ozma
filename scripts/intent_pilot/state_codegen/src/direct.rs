//! Closed-world lowering of individually reviewed function and branch regions.
//! Region signatures canonicalize local bindings and reviewed response labels,
//! while cross-region checks pin globals, exports, calls, effects and order.
#[path = "regions.rs"]
mod regions;
use super::{Graph, R};
use serde_json::json;

impl Graph<'_> {
    fn command_field(&self, symbol: usize) -> Option<&str> {
        let command =
            self.inferred.as_ref()?["evidence"]["graph"]["command_symbol"].as_u64()? as usize;
        let decl = (0..self.nodes.len()).find(|&i| {
            self.k(i) == "variable_declarator"
                && self.parts::<2>(i).is_ok_and(|[id, _]| id == symbol)
        })?;
        let [_, rhs] = self.parts(decl).ok()?;
        let [receiver, field] = self.parts(rhs).ok()?;
        (self.sym(receiver).ok()? == command)
            .then(|| self.tok(field).ok())
            .flatten()
    }

    fn local_name(&self, node: usize) -> R<&str> {
        let symbol = self.sym(node)?;
        if let Some(field) = self.command_field(symbol) {
            return Ok(field);
        }
        for i in 0..self.nodes.len() {
            if self.k(i) != "variable_declarator" {
                continue;
            }
            let [id, rhs] = self.parts(i)?;
            if id != symbol {
                continue;
            }
            return match self.k(rhs) {
                "call_expression" => Ok("found"),
                "binary_expression" if self.proven("increments", rhs) => Ok("next_version"),
                "member_expression" => Ok("deleted_version"),
                "array" => Ok("array"),
                _ => Err("unknown binding".into()),
            };
        }
        Err("unresolved direct local".into())
    }
    // Record fields come from ordered pair edges. Constant JSON fragments
    // are escaped at generation time. Only validated ASCII keys are written raw.
    fn emit_record(&self, obj: usize, context: &str) -> R<String> {
        let mut out = String::from("out.push('{');\n");
        for (pos, pair) in self.named(obj).into_iter().enumerate() {
            let [field, v] = self.parts(pair)?;
            let mut literal = format!(
                "{}{}:",
                if pos == 0 { "" } else { "," },
                json!(self.tok(field)?)
            );
            let mut dynamic = String::new();
            match self.k(v) {
                "string" => literal.push_str(&json!(self.text(v)?).to_string()),
                "number" | "true" | "false" => literal.push_str(self.tok(v)?),
                "call_expression" => {
                    dynamic = concat!(
                        "out.push('\"');kernel_checksum::append(",
                        "state.rows.iter().map(|(k,r)|(k.as_str(),r.value,r.version)),out);",
                        "out.push('\"');"
                    )
                    .into();
                }
                "subscript_expression" => dynamic = "quoted(out,key);".into(),
                "identifier" if context == "error" => dynamic = "out.push_str(code);".into(),
                "identifier" if self.local_name(v).ok() == Some("array") => {
                    let item = (0..self.nodes.len())
                        .find_map(|i| {
                            if self.k(i) != "call_expression" {
                                return None;
                            }
                            let [callee, args] = self.parts(i).ok()?;
                            let [receiver, method] = self.parts(callee).ok()?;
                            if self.sym(receiver).ok()? != self.sym(v).ok()?
                                || self.tok(method).ok()? != "push"
                            {
                                return None;
                            }
                            Some(self.parts::<1>(args).ok()?[0])
                        })
                        .ok_or("item")?;
                    dynamic = format!(
                        concat!(
                            "out.push('[');for (pos,(key,row)) in state.rows.iter().enumerate() {{",
                            " if pos!=0 {{out.push(',')}} {} }} out.push(']');"
                        ),
                        self.emit_record(item, "item")?
                    );
                }
                "identifier" if self.local_name(v).ok() == Some("key") => {
                    dynamic = "quoted(out,key);".into();
                }
                _ => {
                    let expression = match self.k(v) {
                        "identifier" => self.local_name(v)?.to_owned(),
                        "member_expression" => {
                            let [_, prop] = self.parts(v)?;
                            match self.tok(prop)? {
                                "size" | "length" => "state.rows.len()".into(),
                                "seq" => "state.seq".into(),
                                name @ ("value" | "version") => format!(
                                    "{}.{name}",
                                    if context == "item" {
                                        "row"
                                    } else {
                                        "found.unwrap()"
                                    }
                                ),
                                _ => return Err("unsupported member".into()),
                            }
                        }
                        _ => return Err("unsupported output".into()),
                    };
                    dynamic = format!("write!(out,\"{{}}\",{expression}).unwrap();");
                }
            }
            out.push_str(&format!("out.push_str({literal:?});{dynamic}\n"));
        }
        out.push_str("out.push('}');\n");
        Ok(out)
    }

    fn direct_condition(&self, i: usize) -> R<String> {
        match self.k(i) {
            "parenthesized_expression" => self.direct_condition(self.parts::<1>(i)?[0]),
            "binary_expression" => {
                let [l, r] = self.parts(i)?;
                let op = match self.op(i)? {
                    "===" => "==",
                    "!==" => "!=",
                    x @ ("&&" | "||") => {
                        return Ok(format!(
                            "({}) {x} ({})",
                            self.direct_condition(l)?,
                            self.direct_condition(r)?
                        ))
                    }
                    _ => return Err("condition".into()),
                };
                Ok(match self.k(r) {
                    "undefined" => "found.is_none()".into(),
                    "string" => format!("op {op} {:?}", self.text(r)?),
                    "binary_expression" if self.proven("increments", r) => {
                        "state.seq.checked_add(1)!=Some(seq)".into()
                    }
                    _ => return Err("guard".into()),
                })
            }
            "call_expression" => Ok("state.rows.contains_key(key)".into()),
            "unary_expression" => {
                let [call] = self.parts(i)?;
                let [_, args] = self.parts(call)?;
                Ok(match self.local_name(self.parts::<1>(args)?[0])? {
                    "key" => "!kernel_key::valid(key)".into(),
                    "seq" => "raw_seq.is_none()".into(),
                    "value" => "raw_value.is_none()".into(),
                    _ => return Err("unknown guard".into()),
                })
            }
            _ => Err("unsupported condition".into()),
        }
    }

    fn direct_block(&self, body: usize) -> R<String> {
        let mut out = String::new();
        let statements = self.named(body);
        let root = self.inferred.as_ref().ok_or("inference")?["evidence"]["graph"]
            ["reduce_body_id"]
            == body;
        for (pos, &stmt) in statements.iter().enumerate() {
            out.push_str(&format!("// node {stmt}\n"));
            match self.k(stmt) {
                "if_statement" => {
                    let [test, block] = self.parts(stmt)?;
                    if root && pos == 0 {
                        continue;
                    } // combined with the op type guard by decode
                    if root && pos == 2 {
                        let [_, first_block] = self.parts(statements[0])?;
                        let [first] = self.parts(first_block)?;
                        let error = |ret| -> R<&str> {
                            let [record] = self.parts(ret)?;
                            let [_, pair, _] = self.parts(record)?;
                            let [_, call] = self.parts(pair)?;
                            let [_, args] = self.parts(call)?;
                            self.text(self.parts::<1>(args)?[0])
                        };
                        if error(first)? != error(self.parts::<1>(block)?[0])? {
                            return Err("distinct decoder errors".into());
                        }
                        out.push_str(&format!("let Command::Op{{op,key,seq:raw_seq,value:raw_value}}=cmd else {{ {} }};let op=op.as_ref();let key=key.as_deref().unwrap_or(\"\");let seq=raw_seq.unwrap_or_default();let value=raw_value.unwrap_or_default();\n",self.direct_block(block)?));
                    } else {
                        out.push_str(&format!(
                            "if {} {{ {} }}\n",
                            self.direct_condition(test)?,
                            self.direct_block(block)?
                        ));
                    }
                }
                "return_statement" => {
                    let [record] = self.parts(stmt)?;
                    let [_, reply, stop] = self.parts(record)?;
                    let [_, v] = self.parts(reply)?;
                    if self.k(v) == "object" {
                        out.push_str(&self.emit_record(v, "reply")?)
                    } else {
                        let [_, args] = self.parts(v)?;
                        let [code] = self.parts(args)?;
                        let escaped = json!(self.text(code)?).to_string();
                        out.push_str(&format!("error(out,{escaped:?});"));
                    }
                    out.push_str(&format!(
                        "return {};\n",
                        self.tok(self.parts::<2>(stop)?[1])?
                    ));
                }
                "variable_declaration" => {
                    let [decl] = self.parts(stmt)?;
                    let [name, rhs] = self.parts(decl)?;
                    out.push_str(match self.local_name(name)? {
                        "found" => "let found=state.rows.get(key).copied();\n",
                        "next_version" if self.proven("increments", rhs) => {
                            "let next_version=found.unwrap().version.checked_add(1).unwrap();\n"
                        }
                        "deleted_version" => "let deleted_version=found.unwrap().version;\n",
                        "op" | "key" | "value" | "seq" | "array" => "",
                        _ => return Err("unhandled binding".into()),
                    });
                }
                "for_statement" => {} // fused with snapshot writer
                "expression_statement" => {
                    let [expr] = self.parts(stmt)?;
                    if self.k(expr) == "assignment_expression" {
                        out.push_str("state.seq=seq;\n");
                        continue;
                    }
                    let [callee, args] = self.parts(expr)?;
                    let [_, name] = self.parts(callee)?;
                    match self.tok(name)? {
                        "sort" | "forEach" => {} // ASCII BTreeMap iteration is already sorted
                        "delete" => out.push_str("state.rows.remove(key);\n"),
                        "set" => {
                            let [_, row] = self.parts(args)?;
                            if !self.proven("rows", row) {
                                return Err("missing row".into());
                            }
                            let [_, version] = self.parts(row)?;
                            let [_, v] = self.parts(version)?;
                            let ver = if self.k(v) == "number" {
                                self.tok(v)?.to_owned()
                            } else {
                                self.local_name(v)?.to_owned()
                            };
                            out.push_str(&format!(
                                "state.rows.insert(key.to_owned(),Row{{value,version:{ver}}});\n"
                            ));
                        }
                        _ => return Err("unsupported call".into()),
                    }
                }
                _ => return Err("unsupported statement".into()),
            }
        }
        Ok(out)
    }

    pub(super) fn direct(&self) -> R<Vec<(&'static str, String)>> {
        let constants = self.validate_reviewed_regions()?;
        let [seed, prime, mask] = constants[..] else {
            return Err("checksum parameters".into());
        };
        let checksum = format!(
            r#"use std::fmt::Write;
pub fn append<'a>(rows:impl Iterator<Item=(&'a str,i64,i64)>,out:&mut String){{
    let mut hash={seed}u64;
    let mut text=String::with_capacity(64);
    for (key,value,version) in rows {{
        text.clear();write!(text,"{{key}}:{{value}}:{{version}};").unwrap();
        for unit in text.encode_utf16() {{ hash=(hash ^ u64::from(unit)).wrapping_mul({prime}) & {mask}; }}
    }}
    write!(out,"{{hash:016x}}").unwrap();
}}"#
        );
        let key = r#"pub fn valid(key:&str)->bool {(1..=32).contains(&key.len()) && key.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c,b'_'|b'-'|b'.'))}"#;
        let mut main = String::new();
        for node in 0..self.nodes.len() {
            if self.k(node) != "variable_declarator" {
                continue;
            }
            let [name, _] = self.parts(node)?;
            let Some(field) = self.command_field(name) else {
                continue;
            };
            main.push_str(&format!(
                "const FIELD_{}:&str={field:?};\n",
                field.to_uppercase()
            ));
        }
        let reduce = self.inferred.as_ref().ok_or("inference")?["evidence"]["graph"]
            ["reduce_body_id"]
            .as_u64()
            .ok_or("reduce body")? as usize;
        let error = self
            .named(0)
            .into_iter()
            .find(|&i| {
                self.k(i) == "function_declaration"
                    && self.tok(self.named(i)[0]).ok() == Some("errorReply")
            })
            .ok_or("error function")?;
        let [_, _, body] = self.parts(error)?;
        let [ret] = self.parts(body)?;
        let [record] = self.parts(ret)?;
        main.push_str(include_str!("../direct_command.rs"));
        main.push_str(include_str!("../direct_stream.rs"));
        main.push_str(&format!(r#"
fn quoted(out:&mut String,key:&str){{out.push('"');out.push_str(key);out.push('"');}}
fn error(out:&mut String,code:&str){{ {} }}
fn step(state:&mut State,input:Result<Command<'_>,&'static str>,out:&mut String)->bool {{
    let cmd=match input {{Ok(c)=>c,Err(e)=>{{ error(out,&serde_json::to_string(e).unwrap());return false }} }};
    {}
}}
"#,self.emit_record(record,"error")?,self.direct_block(reduce)?));
        Ok(vec![
            ("main.rs", main),
            ("kernel_key.rs", key.into()),
            ("kernel_checksum.rs", checksum),
        ])
    }
}
