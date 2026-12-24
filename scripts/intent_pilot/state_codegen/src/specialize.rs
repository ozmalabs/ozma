use super::{Graph, R};

impl Graph<'_> {
    /// Lower only a zero-based loop whose induction variable and array
    /// binding cannot be reassigned in the body. Re-read length on each
    /// iteration so mutation of the underlying array is still observable.
    pub(super) fn indexed_loop(&self, i: usize) -> Option<R<String>> {
        let [init, cond, update, body] = self.parts(i).ok()?;
        let [decl] = self.parts(init).ok()?;
        let [var, zero] = self.parts(decl).ok()?;
        let id = self.sym(var).ok()?;
        let [lhs, len] = self.parts(cond).ok()?;
        let [array, prop] = self.parts(len).ok()?;
        let collection = self.sym(array).ok()?;
        let [counter] = self.parts(update).ok()?;
        if self.k(init) != "variable_declaration"
            || self.k(decl) != "variable_declarator"
            || self.k(zero) != "number"
            || self.tok(zero).ok()? != "0"
            || self.k(cond) != "binary_expression"
            || self.op(cond).ok()? != "<"
            || self.sym(lhs).ok()? != id
            || self.k(len) != "member_expression"
            || self.tok(prop).ok()? != "length"
            || self.k(update) != "update_expression"
            || self.op(update).ok()? != "++"
            || self.sym(counter).ok()? != id
            || id == collection
        {
            return None;
        }
        let mut stack = vec![body];
        while let Some(node) = stack.pop() {
            if matches!(
                self.k(node),
                "variable_declarator"
                    | "assignment_expression"
                    | "augmented_assignment_expression"
                    | "update_expression"
            ) {
                let first = *self.named(node).first()?;
                if self.sym(first).is_ok_and(|s| s == id || s == collection) {
                    return None;
                }
            }
            stack.extend(self.named(node));
        }
        let block = match self.block(body) {
            Ok(code) => code,
            Err(e) => return Some(Err(e)),
        };
        Some(Ok(format!(
            r#"// graph node {i}: indexed loop
{{let mut cursor=0usize;
loop {{
    v{id}=V::Num(cursor as i64);
    let limit=match &v{collection} {{V::Arr(a)=>a.borrow().len(),V::Str(t)=>t.encode_utf16().count(),_=>panic!("length domain")}};
    if cursor>=limit {{break}}
    tick();
    {block}
    cursor+=1;
}}
}}
"#
        )))
    }
    // BTreeMap order differs from JS Map insertion order. Only specialize
    // the observed key collector when an immediate sort hides that difference.
    pub(super) fn check_iteration_order(&self, statements: &[usize]) -> R<()> {
        for (pos, &stmt) in statements.iter().enumerate() {
            if self.k(stmt) != "expression_statement" {
                continue;
            }
            let [call] = self.parts(stmt)?;
            if self.k(call) != "call_expression" {
                continue;
            }
            let [callee, args] = self.parts(call)?;
            let [_, name] = self.parts(callee)?;
            if self.tok(name)? != "forEach" {
                continue;
            }
            let [callback] = self.parts(args)?;
            let [_, body] = self.parts(callback)?;
            let [push_stmt] = self.parts(body)?;
            let [push] = self.parts(push_stmt)?;
            let [method, _] = self.parts(push)?;
            let [target, _] = self.parts(method)?;
            let next = *statements.get(pos + 1).ok_or("observable map order")?;
            let [sort] = self.parts(next)?;
            let [sort_method, sort_args] = self.parts(sort)?;
            let [receiver, key] = self.parts(sort_method)?;
            if self.k(next) != "expression_statement"
                || self.k(sort) != "call_expression"
                || self.tok(key)? != "sort"
                || self.sym(receiver)? != self.sym(target)?
                || !self.named(sort_args).is_empty()
            {
                return Err("observable map order".into());
            }
        }
        Ok(())
    }
    // A left-associated chain starting with an ASCII map key and a literal
    // delimiter is string concatenation thereafter. Avoid five intermediate
    // V::Str constructions. Preserve the exact separators from the graph.
    pub(super) fn row_text(&self, i: usize) -> Option<String> {
        let mut at = i;
        let mut suffix = Vec::new();
        while self.k(at) == "binary_expression" && self.op(at).ok()? == "+" {
            let [l, r] = self.parts(at).ok()?;
            suffix.push(r);
            at = l;
        }
        let [end, version, middle, value, start]: [usize; 5] = suffix.try_into().ok()?;
        let key = self.sym(at).ok()?;
        if [start, middle, end]
            .iter()
            .any(|&id| self.k(id) != "string")
            || self.k(value) != "member_expression"
            || self.k(version) != "member_expression"
        {
            return None;
        }
        let [base, field] = self.parts(value).ok()?;
        let [other, last] = self.parts(version).ok()?;
        if self.sym(base).ok()? != self.sym(other).ok()?
            || self.tok(field).ok()? != "value"
            || self.tok(last).ok()? != "version"
        {
            return None;
        }
        let first = self.text(start).ok()?;
        let second = self.text(middle).ok()?;
        let tail = self.text(end).ok()?;
        let a = self.expr(value).ok()?;
        let b = self.expr(version).ok()?;
        Some(format!(
            r#"{{let (V::Str(key),V::Num(value),V::Num(version))=(&v{key},{a},{b}) else {{panic!("row text domain")}}; V::Str(format!("{{}}{{}}{{}}{{}}{{}}{{}}",key,{first:?},value,{second:?},version,{tail:?}).into())}}"#
        ))
    }
    pub(super) fn proven(&self, class: &str, node: usize) -> bool {
        self.inferred
            .as_ref()
            .and_then(|v| v[class].as_array())
            .is_some_and(|ids| ids.iter().any(|id| *id == node))
    }

    // Only boolean contexts permit this lowering: value-producing && / ||
    // must continue to return the chosen operand, including non-booleans.
    pub(super) fn condition(&self, i: usize) -> R<String> {
        match self.k(i) {
            "parenthesized_expression" => self.condition(self.parts::<1>(i)?[0]),
            "unary_expression" if self.op(i)? == "!" => {
                Ok(format!("!({})", self.condition(self.parts::<1>(i)?[0])?))
            }
            "binary_expression" => {
                let [l, r] = self.parts(i)?;
                let op = self.op(i)?;
                if matches!(op, "||" | "&&") {
                    return Ok(format!(
                        "({}) {op} ({})",
                        self.condition(l)?,
                        self.condition(r)?
                    ));
                }
                if matches!(op, "===" | "!==") && self.k(l) == "identifier" && self.k(r) == "string"
                {
                    let v = self.sym(l)?;
                    let text = self.text(r)?;
                    let negate = if op == "!==" { "!" } else { "" };
                    return Ok(format!(
                        "{negate}matches!(&v{v},V::Str(text) if text.as_str()=={text:?})"
                    ));
                }
                if matches!(op, "===" | "!==")
                    && self.k(l) == "identifier"
                    && matches!(self.k(r), "undefined" | "null")
                {
                    let v = self.sym(l)?;
                    let pattern = if self.k(r) == "null" {
                        "V::Null"
                    } else {
                        "V::U"
                    };
                    let negate = if op == "!==" { "!" } else { "" };
                    return Ok(format!("{negate}matches!(&v{v},{pattern})"));
                }
                if matches!(op, "===" | "!==")
                    && self.k(l) == "unary_expression"
                    && self.op(l)? == "typeof"
                    && self.k(r) == "string"
                {
                    let [arg] = self.parts(l)?;
                    let v = self.sym(arg)?;
                    let negate = if op == "!==" { "!" } else { "" };
                    let pattern = match self.text(r)? {
                        "string" => Some("V::Str(_)"),
                        "number" => Some("V::Num(_)"),
                        "object" => {
                            Some("V::Null|V::Obj(_)|V::Arr(_)|V::Map(_)|V::Row(_)|V::Record(_)|V::Regex(_)")
                        }
                        _ => None,
                    };
                    if let Some(pattern) = pattern {
                        return Ok(format!("{negate}matches!(&v{v},{pattern})"));
                    }
                }
                Ok(format!("truth(&{})", self.expr(i)?))
            }
            _ => Ok(format!("truth(&{})", self.expr(i)?)),
        }
    }

    // Match the induction variable, receiver, and recurrence by binding,
    // independent of names. Iterate UTF-16 once instead of allocating and
    // rescanning the string for every indexed read. All operands are checked
    // before entering the fast path. Other loops retain the generic lowering.
    pub(super) fn rolling_loop(&self, i: usize) -> Option<String> {
        let [init, cond, update, body] = self.parts(i).ok()?;
        let one = |x| self.parts::<1>(x).ok().map(|a| a[0]);
        let [counter, zero] = self.parts(one(init)?).ok()?;
        let index = self.sym(counter).ok()?;
        let [left, length] = self.parts(cond).ok()?;
        let [receiver, property] = self.parts(length).ok()?;
        let text = self.sym(receiver).ok()?;
        if self.k(init) != "variable_declaration"
            || self.k(zero) != "number"
            || self.tok(zero).ok()? != "0"
            || self.k(cond) != "binary_expression"
            || self.op(cond).ok()? != "<"
            || self.sym(left).ok()? != index
            || self.k(length) != "member_expression"
            || self.tok(property).ok()? != "length"
            || self.k(update) != "update_expression"
            || self.op(update).ok()? != "++"
            || self.sym(one(update)?).ok()? != index
            || self.k(body) != "statement_block"
        {
            return None;
        }
        let [a, b] = self.parts(body).ok()?;
        let xor = one(a)?;
        let assign = one(b)?;
        let [acc, convert] = self.parts(xor).ok()?;
        let hash = self.sym(acc).ok()?;
        let [bigint, args] = self.parts(convert).ok()?;
        let call = one(args)?;
        let [method, argv] = self.parts(call).ok()?;
        let [source, name] = self.parts(method).ok()?;
        if self.k(a) != "expression_statement"
            || self.k(b) != "expression_statement"
            || self.k(xor) != "augmented_assignment_expression"
            || self.op(xor).ok()? != "^="
            || self.k(convert) != "call_expression"
            || self.tok(bigint).ok()? != "BigInt"
            || self.k(call) != "call_expression"
            || self.k(method) != "member_expression"
            || self.tok(name).ok()? != "charCodeAt"
            || self.sym(source).ok()? != text
            || self.sym(one(argv)?).ok()? != index
        {
            return None;
        }
        let [target, and] = self.parts(assign).ok()?;
        let [paren, mask] = self.parts(and).ok()?;
        let mul = one(paren)?;
        let [prior, factor] = self.parts(mul).ok()?;
        if self.k(assign) != "assignment_expression"
            || self.sym(target).ok()? != hash
            || self.k(and) != "binary_expression"
            || self.op(and).ok()? != "&"
            || self.k(paren) != "parenthesized_expression"
            || self.k(mul) != "binary_expression"
            || self.op(mul).ok()? != "*"
            || self.sym(prior).ok()? != hash
        {
            return None;
        }
        let prime = self.sym(factor).ok()?;
        let mask = self.sym(mask).ok()?;
        let mut ids = [index, text, hash, prime, mask];
        ids.sort_unstable();
        if ids.windows(2).any(|w| w[0] == w[1]) {
            return None;
        }
        Some(format!(
            r#"// graph node {i}: checked UTF-16 recurrence
{{
    let (V::Str(input),V::Big(mut h),V::Big(p),V::Big(m))=(&v{text},v{hash}.clone(),&v{prime},&v{mask}) else {{ panic!("recurrence domain"); }};
    let mut n=0i64;
    for unit in input.encode_utf16() {{ tick(); h=(h ^ u64::from(unit)).wrapping_mul(*p) & *m; n+=1; }}
    v{hash}=V::Big(h); v{index}=V::Num(n);
}}
"#
        ))
    }
}
