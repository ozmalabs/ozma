//! Lower an integer-only stream module. Discover state from module declarations,
//! pure functions from their bodies, and the entry from the exported binding.
use super::{Graph, R};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const SAFE: i64 = 9_007_199_254_740_991;
const CHECK: &str =
    "fn safe(x:i64)->i64{assert!((-9007199254740991..=9007199254740991).contains(&x));x}\n";
fn hash(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

struct Function {
    params: Vec<usize>,
    body: Vec<usize>,
    id: usize,
}
struct Module<'a> {
    g: &'a Graph<'a>,
    state: BTreeMap<String, usize>,
    initial: Vec<i64>,
    functions: BTreeMap<String, Function>,
    entry: String,
    kernels: BTreeMap<String, String>,
    resolved: BTreeMap<String, String>,
    visiting: BTreeSet<String>,
    closures: BTreeMap<String, Vec<String>>,
    costs: BTreeMap<String, usize>,
    calls: BTreeMap<String, usize>,
}

impl<'a> Module<'a> {
    fn read(g: &'a Graph<'a>) -> R<Self> {
        let mut state = BTreeMap::new();
        let mut initial = vec![];
        let mut functions = BTreeMap::new();
        let mut export = None;
        for i in g.named(0) {
            match g.k(i) {
                "variable_declaration" => {
                    for d in g.named(i) {
                        let [name, init] = g.parts(d)?;
                        if g.k(d) != "variable_declarator"
                            || g.k(name) != "identifier"
                            || g.k(init) != "number"
                        {
                            return Err("non-integer state".into());
                        }
                        if state
                            .insert(g.tok(name)?.to_owned(), initial.len())
                            .is_some()
                        {
                            return Err("duplicate state".into());
                        }
                        initial.push(integer(g.tok(init)?)?);
                    }
                }
                "function_declaration" => {
                    let [name, params, block] = g.parts(i)?;
                    let params = g.params(params)?;
                    if params.len() != 2
                        || params[0] == params[1]
                        || g.k(block) != "statement_block"
                    {
                        return Err("binary function ABI".into());
                    }
                    let mut body = g.named(block);
                    let ret = body.pop().ok_or("empty function")?;
                    if g.k(ret) != "return_statement" {
                        return Err("missing return".into());
                    }
                    for s in &mut body {
                        if g.k(*s) != "expression_statement" {
                            return Err("unsupported effect".into());
                        }
                        *s = g.parts::<1>(*s)?[0];
                    }
                    let [expr] = g.parts(ret)?;
                    if g.k(expr) == "sequence_expression" {
                        body.extend(g.named(expr))
                    } else {
                        body.push(expr)
                    }
                    if functions
                        .insert(
                            g.tok(name)?.to_owned(),
                            Function {
                                params,
                                body,
                                id: i,
                            },
                        )
                        .is_some()
                    {
                        return Err("duplicate function".into());
                    }
                }
                "export_statement" => {
                    let [clause] = g.parts(i)?;
                    let [spec] = g.parts(clause)?;
                    if g.k(clause) != "export_clause"
                        || g.k(spec) != "export_specifier"
                        || export.is_some()
                    {
                        return Err("export shape".into());
                    }
                    let ids = g.named(spec);
                    if !(1..=2).contains(&ids.len()) || g.tok(*ids.last().unwrap())? != "step" {
                        return Err("export name".into());
                    }
                    export = Some(g.tok(ids[0])?.to_owned());
                }
                _ => return Err(format!("unsupported module node {i}")),
            }
        }
        let entry = export.unwrap_or_else(|| "step".into());
        if state.is_empty()
            || state.len() > 32
            || functions.len() > 32
            || !functions.contains_key(&entry)
            || state.keys().any(|n| functions.contains_key(n))
        {
            return Err("module domain".into());
        }
        Ok(Self {
            g,
            state,
            initial,
            functions,
            entry,
            kernels: BTreeMap::new(),
            resolved: BTreeMap::new(),
            visiting: BTreeSet::new(),
            closures: BTreeMap::new(),
            costs: BTreeMap::new(),
            calls: BTreeMap::new(),
        })
    }

    fn expression(&mut self, i: usize, owner: &str, deps: &mut Vec<String>) -> R<String> {
        let g = self.g;
        match g.k(i) {
            "identifier" => {
                if let Ok(id) = g.sym(i) {
                    let slot = self.functions[owner]
                        .params
                        .iter()
                        .position(|&p| p == id)
                        .ok_or("foreign parameter")?;
                    return Ok(format!("a{slot}"));
                }
                if owner != self.entry {
                    return Err("captured mutable state".into());
                }
                let slot = self.state.get(g.tok(i)?).ok_or("unknown read")?;
                Ok(format!("s{slot}"))
            }
            "number" => Ok(format!("{}i64", integer(g.tok(i)?)?)),
            "parenthesized_expression" => self.expression(g.parts::<1>(i)?[0], owner, deps),
            "binary_expression" => {
                let [a, b] = g.parts(i)?;
                let op = match g.op(i)? {
                    "+" => "checked_add",
                    "-" => "checked_sub",
                    "*" => "checked_mul",
                    _ => return Err("operator".into()),
                };
                let left = self.expression(a, owner, deps)?;
                let right = self.expression(b, owner, deps)?;
                Ok(format!(
                    "safe(({left}).{op}({right}).expect(\"integer overflow\"))"
                ))
            }
            "call_expression" => {
                let [callee, args] = g.parts(i)?;
                let [a, b] = g.parts(args)?;
                if g.k(callee) != "identifier" || g.sym(callee).is_ok() || g.k(args) != "arguments"
                {
                    return Err("indirect call".into());
                }
                let target = self.kernel(g.tok(callee)?)?;
                let calls = self.calls.entry(owner.into()).or_default();
                *calls += self.costs[&target];
                if *calls > 256 {
                    return Err("expanded call budget".into());
                }
                let pos = deps.iter().position(|d| *d == target).unwrap_or_else(|| {
                    deps.push(target.clone());
                    deps.len() - 1
                });
                let f = if owner == self.entry {
                    format!("call_{target}")
                } else {
                    format!("f{pos}")
                };
                let x = self.expression(a, owner, deps)?;
                let y = self.expression(b, owner, deps)?;
                Ok(format!("{f}({x},{y})"))
            }
            _ => Err(format!("unsupported expression {i}")),
        }
    }

    fn kernel(&mut self, name: &str) -> R<String> {
        if let Some(id) = self.resolved.get(name) {
            return Ok(id.clone());
        }
        if name == self.entry || !self.visiting.insert(name.into()) {
            return Err("recursive call".into());
        }
        let [ret] = self.functions.get(name).ok_or("unknown function")?.body[..] else {
            return Err("impure helper".into());
        };
        let mut deps = vec![];
        let expr = self.expression(ret, name, &mut deps)?;
        // A helper's ABI accepts its direct callees as function pointers. Only
        // the final application links the independently compiled libraries.
        let args = (0..deps.len())
            .map(|n| format!(",f{n}:fn(i64,i64)->i64"))
            .collect::<String>();
        let code = format!(
            "// dependencies: {}\n{CHECK}pub fn run(a0:i64,a1:i64{args})->i64{{{expr}}}\n",
            deps.join(",")
        );
        let id = format!("kernel_{}", hash(&code));
        self.costs
            .insert(id.clone(), 1 + self.calls.get(name).copied().unwrap_or(0));
        self.closures.insert(id.clone(), deps);
        self.kernels.insert(id.clone(), code);
        self.resolved.insert(name.into(), id.clone());
        self.visiting.remove(name);
        Ok(id)
    }

    fn lower(&mut self, block: bool) -> R<String> {
        let entry = self.entry.clone();
        let body = self.functions[&entry].body.clone();
        let (&ret, writes) = body.split_last().ok_or("missing result")?;
        let mut deps = vec![];
        let mut updates = String::new();
        let mut written = BTreeSet::new();
        for &stmt in writes {
            let [lhs, rhs] = self.g.parts(stmt)?;
            if self.g.k(stmt) != "assignment_expression"
                || self.g.k(lhs) != "identifier"
                || self.g.sym(lhs).is_ok()
            {
                return Err("state write".into());
            }
            let slot = *self.state.get(self.g.tok(lhs)?).ok_or("undeclared state")?;
            written.insert(slot);
            let expr = self.expression(rhs, &entry, &mut deps)?;
            updates.push_str(&format!("s{slot}={expr};\n"));
        }
        let result = self.expression(ret, &entry, &mut deps)?;
        if written.len() != self.state.len() || self.resolved.len() + 1 != self.functions.len() {
            return Err("unused state or function".into());
        }
        self.closures.insert("main".into(), deps);
        let mut code = String::from(CHECK);
        for (id, callees) in &self.closures {
            if id == "main" {
                continue;
            }
            let args = callees
                .iter()
                .map(|c| format!(",call_{c}"))
                .collect::<String>();
            code.push_str(&format!(
                "fn call_{id}(x:i64,y:i64)->i64{{{id}::run(x,y{args})}}\n"
            ));
        }
        let init = self
            .initial
            .iter()
            .enumerate()
            .map(|(i, v)| format!("let mut s{i}={v}i64;\n"))
            .collect::<String>();
        let flush = if block {
            "if (_index+1)%256==0 {out.flush().unwrap()}"
        } else {
            "out.flush().unwrap()"
        };
        let counter = if block { "_index" } else { "_" };
        code.push_str(&format!(
            r#"fn main(){{
use std::io::{{BufRead,Write,Read}};
let mut input=std::io::stdin().lock();let mut out=std::io::BufWriter::new(std::io::stdout().lock());
let batch=match std::env::args().nth(1).as_deref(){{None=>false,Some("--batch")=>true,_=>panic!("mode")}};
let mut staged=Vec::new();
{init}let mut line=String::new();
for {counter} in 0..65536 {{
    line.clear();if input.by_ref().take(129).read_line(&mut line).unwrap()==0 {{break}}
    assert!(line.len()<=128 && line.ends_with('\n'));
    let [a0,a1]=serde_json::from_str::<[i64;2]>(&line).unwrap().map(safe);
    {updates}let result={result};
    if batch {{writeln!(staged,"{{result}}").unwrap()}}else{{writeln!(out,"{{result}}").unwrap();{flush}}}
}}
assert!(input.fill_buf().unwrap().is_empty());
out.write_all(&staged).unwrap();
}}
"#
        ));
        Ok(code)
    }
}

fn integer(s: &str) -> R<i64> {
    let n = s.parse::<i64>().map_err(|_| "integer")?;
    if !(0..=SAFE).contains(&n) || n.to_string() != s {
        return Err("literal range".into());
    }
    Ok(n)
}

pub(super) fn generate(g: &Graph<'_>, out: &Path, block: bool) -> R<Value> {
    let mut m = Module::read(g)?;
    let main = m.lower(block)?;
    if out.exists() {
        return Err("use a fresh source directory".into());
    }
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let mut pins = BTreeMap::new();
    m.kernels.insert("main".into(), main);
    for (id, code) in &m.kernels {
        std::fs::write(out.join(format!("{id}.rs")), code).map_err(|e| e.to_string())?;
        pins.insert(id, hash(code));
    }
    let states=m.state.iter().map(|(name,&slot)|json!({"name":name,"slot":slot,"initial":m.initial[slot],"type":"safe_integer"})).collect::<Vec<_>>();
    let functions=m.functions.iter().map(|(name,f)|json!({"name":name,"node":f.id,"component":m.resolved.get(name).map_or("main",String::as_str)})).collect::<Vec<_>>();
    let catalog = json!({"schema":"ozma.shared/1","states":states,"functions":functions,"dependencies":m.closures,"sources":pins,"authorized":false});
    std::fs::write(out.join("components.json"), catalog.to_string()).map_err(|e| e.to_string())?;
    Ok(catalog)
}
