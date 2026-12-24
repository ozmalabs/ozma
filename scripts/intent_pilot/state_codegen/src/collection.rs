//! Match a keyed collection update and a pure, sorted list projection. The
//! event schema comes from the bounded host; field paths come from Map.set.
use super::{Graph, R};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

fn require(ok: bool, why: &str) -> R<()> {
    if ok {
        Ok(())
    } else {
        Err(why.into())
    }
}

impl Graph<'_> {
    fn shape<const N: usize>(&self, i: usize, kind: &str) -> R<[usize; N]> {
        require(self.k(i) == kind, &format!("expected {kind} at {i}"))?;
        self.parts(i)
    }
    fn method_parts<const N: usize>(&self, i: usize, name: &str) -> R<(usize, [usize; N])> {
        let [callee, args] = self.shape(i, "call_expression")?;
        let [base, key] = self.shape(callee, "member_expression")?;
        require(self.tok(key)? == name, "collection method")?;
        Ok((base, self.shape(args, "arguments")?))
    }
    fn operation(&self, i: usize, op: &str) -> R<[usize; 2]> {
        require(
            self.k(i) == "binary_expression" && self.op(i)? == op,
            "collection operator",
        )?;
        self.parts(i)
    }
    fn slot(&self, i: usize, event: usize, index: &str) -> R<()> {
        let [base, k] = self.shape(i, "subscript_expression")?;
        require(
            self.sym(base)? == event && self.k(k) == "number" && self.tok(k)? == index,
            "event slot",
        )
    }
    fn global(&self, i: usize, name: &str) -> R<()> {
        require(
            self.k(i) == "identifier" && self.sym(i).is_err() && self.tok(i)? == name,
            "global receiver",
        )
    }
    fn field_root(&self, mut i: usize, path: &[&str]) -> R<usize> {
        for key in path.iter().rev() {
            let [base, member] = self.shape(i, "member_expression")?;
            require(self.tok(member)? == *key, "record field path")?;
            i = base;
        }
        self.sym(i)
    }
    fn field_pair(&self, i: usize) -> R<(&str, usize)> {
        let [k, v] = self.shape(i, "pair")?;
        let key = self.tok(k)?;
        require(
            self.k(k) == "property_identifier" && key != "__proto__",
            "record key",
        )?;
        Ok((key, v))
    }
    fn mutation(&self, i: usize, event: usize, opcode: &str, table: &str) -> R<usize> {
        let [test, body] = self.shape(i, "if_statement")?;
        let [test] = self.shape(test, "parenthesized_expression")?;
        let [input, n] = self.operation(test, "===")?;
        self.slot(input, event, "0")?;
        require(self.k(n) == "number" && self.tok(n)? == opcode, "opcode")?;
        let [effect, ret] = self.shape(body, "statement_block")?;
        let [size] = self.shape(ret, "return_statement")?;
        let [map, key] = self.shape(size, "member_expression")?;
        self.global(map, table)?;
        require(self.tok(key)? == "size", "size return")?;
        Ok(self.shape::<1>(effect, "expression_statement")?[0])
    }
    fn collection_plan(&self) -> R<Value> {
        let [state, entry] = self.shape(0, "program")?;
        let [decl] = self.shape(state, "variable_declaration")?;
        let [binding, init] = self.shape(decl, "variable_declarator")?;
        let table = self.tok(binding)?;
        require(
            !matches!(table, "Map" | "Array" | "step"),
            "shadowed global",
        )?;
        require(self.k(init) == "new_expression", "map constructor")?;
        let constructor = match self.named(init).as_slice() {
            [ctor] => *ctor,
            [ctor, args] => {
                self.shape::<0>(*args, "arguments")?;
                *ctor
            }
            _ => return Err("map initialization".into()),
        };
        self.global(constructor, "Map")?;
        let [name, params, body] = self.shape(entry, "function_declaration")?;
        self.global(name, "step")?;
        let [event] = self.params(params)?[..] else {
            return Err("event ABI".into());
        };
        let [put, del, ret] = self.shape(body, "statement_block")?;
        let (base, [key, record]) =
            self.method_parts(self.mutation(put, event, "0", table)?, "set")?;
        self.global(base, table)?;
        self.slot(key, event, "1")?;
        let [id, nested] = self.shape(record, "object")?;
        let (id, key) = self.field_pair(id)?;
        self.slot(key, event, "1")?;
        let (nested, object) = self.field_pair(nested)?;
        let [score, tags] = self.shape(object, "object")?;
        let (score, number) = self.field_pair(score)?;
        self.slot(number, event, "2")?;
        let (tags, array) = self.field_pair(tags)?;
        self.slot(array, event, "3")?;
        require(score != tags && id != nested, "duplicate record key")?;
        let (base, [key]) = self.method_parts(self.mutation(del, event, "1", table)?, "delete")?;
        self.global(base, table)?;
        self.slot(key, event, "1")?;

        let [view] = self.shape(ret, "return_statement")?;
        let (slice, [mapper]) = self.method_parts(view, "map")?;
        let (sort, [zero, limit]) = self.method_parts(slice, "slice")?;
        require(
            self.k(zero) == "number" && self.tok(zero)? == "0",
            "slice offset",
        )?;
        self.slot(limit, event, "3")?;
        let (filter, [comparator]) = self.method_parts(sort, "sort")?;
        let (from, [predicate]) = self.method_parts(filter, "filter")?;
        let (array, [values]) = self.method_parts(from, "from")?;
        self.global(array, "Array")?;
        let (base, []) = self.method_parts(values, "values")?;
        self.global(base, table)?;

        let [param, condition] = self.shape(predicate, "arrow_function")?;
        let [threshold, membership] = self.operation(condition, "&&")?;
        let [field, min] = self.operation(threshold, ">=")?;
        self.slot(min, event, "1")?;
        let (list, [tag]) = self.method_parts(membership, "includes")?;
        self.slot(tag, event, "2")?;
        let metric = [nested, score];
        require(
            self.sym(param)? == param
                && self.field_root(field, &metric)? == param
                && self.field_root(list, &[nested, tags])? == param,
            "filter capture",
        )?;

        let [params, order] = self.shape(comparator, "arrow_function")?;
        let [a, b] = self.params(params)?[..] else {
            return Err("sort parameters".into());
        };
        let [primary, tie] = self.operation(order, "||")?;
        let [x, y] = self.operation(primary, "-")?;
        let [u, v] = self.operation(tie, "-")?;
        let pair = (self.field_root(x, &metric)?, self.field_root(y, &metric)?);
        require(
            a != b
                && (pair == (a, b) || pair == (b, a))
                && self.field_root(u, &[id])? == a
                && self.field_root(v, &[id])? == b,
            "unstable sort",
        )?;
        let [param, project] = self.shape(mapper, "arrow_function")?;
        let [key, scale, length] = self.shape(project, "array")?;
        require(self.kids[project].len() == 7, "sparse projection")?;
        let [field, factor] = self.operation(scale, "*")?;
        require(
            self.sym(param)? == param
                && self.field_root(key, &[id])? == param
                && self.field_root(field, &metric)? == param
                && self.field_root(length, &[nested, tags, "length"])? == param,
            "projection capture",
        )?;
        let n = self.tok(factor)?.parse::<i64>().map_err(|_| "scale")?;
        require(
            self.k(factor) == "number"
                && (0..=1000).contains(&n)
                && n.to_string() == self.tok(factor)?,
            "scale range",
        )?;
        Ok(
            json!({"table":table,"layout":{"id":id,"record":nested,"numeric":score,"integer_array":tags},"descending":pair==(b,a),"factor":n,"effects":[put,del],"callbacks":[predicate,comparator,mapper]}),
        )
    }
}

pub(super) fn generate(g: &Graph<'_>, out: &Path) -> R<Value> {
    let plan = g.collection_plan()?;
    let main = format!(
        "const DESC:bool={};\nconst FACTOR:i64={};\n{}",
        plan["descending"],
        plan["factor"],
        include_str!("../collection_stream.rs")
    );
    let files = [
        ("main", main.as_str()),
        (
            "kernel_store",
            include_str!("../collection_runtime/kernel_store.rs"),
        ),
        (
            "kernel_view",
            include_str!("../collection_runtime/kernel_view.rs"),
        ),
    ];
    let mut sources = std::collections::BTreeMap::new();
    std::fs::create_dir(out).map_err(|e| e.to_string())?;
    for (id, code) in files {
        std::fs::write(out.join(format!("{id}.rs")), code).map_err(|e| e.to_string())?;
        sources.insert(id, format!("{:x}", Sha256::digest(code.as_bytes())));
    }
    let catalog = json!({"schema":"ozma.shared/1","domain":"collection/1","plan":plan,"sources":sources,"dependencies":{"main":["kernel_store","kernel_view"],"kernel_store":[],"kernel_view":[]},"authorized":false});
    std::fs::write(out.join("components.json"), catalog.to_string()).map_err(|e| e.to_string())?;
    Ok(catalog)
}
