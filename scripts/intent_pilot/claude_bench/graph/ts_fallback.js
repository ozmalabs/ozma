#!/usr/bin/env node
/*
 * Verified TypeScript compiler fallback for the Claude Code mod hook census.
 *
 * The pinned Ozagia tree-sitter-typescript grammar (0.23.2) rejects two valid
 * TypeScript constructs used by the scoped corpus: `export type * from ...`
 * and labeled tuple elements.  This script is invoked only for files whose
 * primary tree-sitter parse has errors.  It parses with the pinned TypeScript
 * compiler API, rejects files with any syntactic parse diagnostics (negative
 * control), and extracts the same function regions and canonical token streams
 * as census.py.  Its region metadata and both canonical streams match the
 * primary tree-sitter extractor on all 2,398 function regions across the
 * 2,636 files the primary parser accepts (see test_fallback.py).
 *
 * Input (stdin JSON):  {"files": [{"path", "fileName", "text"}, ...]}
 * Output (stdout JSON): {"typescript_version", "results": [...]}
 *
 * No source text is emitted in the result or in diagnostics; only locations,
 * function metadata/canonical streams (consumed over stdin by the Rust census),
 * and diagnostic counts/lines/codes are returned.
 */
'use strict'

const fs = require('fs')
const path = require('path')

const DEFAULT_TYPESCRIPT = '/tmp/opencode/claude-bench-tools/node_modules/typescript'
const typescriptPath = process.argv[2] || process.env.TYPESCRIPT_PATH || DEFAULT_TYPESCRIPT

let ts
try {
  ts = require(typescriptPath)
} catch (error) {
  process.stderr.write(`unable to load TypeScript compiler from ${typescriptPath}: ${error.message}\n`)
  process.exit(1)
}

function isJSDocNode(node) {
  return node.kind >= ts.SyntaxKind.FirstJSDocNode && node.kind <= ts.SyntaxKind.LastJSDocNode
}

function splitEscapeContent(content, output) {
  let index = 0
  let fragment = ''
  const flush = () => {
    if (fragment) {
      output.push(['string_fragment', fragment])
      fragment = ''
    }
  }
  while (index < content.length) {
    if (content[index] === '\\') {
      flush()
      const match = /^\\(?:u\{[0-9a-fA-F]+\}|u[0-9a-fA-F]{4}|x[0-9a-fA-F]{2}|[0-7]{1,3}|\r\n|[\s\S])/.exec(
        content.slice(index),
      )
      const escape = match ? match[0] : '\\'
      output.push(['escape_sequence', escape])
      index += escape.length
    } else {
      fragment += content[index]
      index += 1
    }
  }
  flush()
}

function splitString(raw) {
  const quote = raw[0]
  const output = [[quote, quote]]
  splitEscapeContent(raw.slice(1, -1), output)
  output.push([quote, quote])
  return output
}

function splitTemplate(raw) {
  const output = []
  if (raw[0] === '`') {
    output.push(['`', '`'])
  } else if (raw[0] === '}') {
    output.push(['}', '}'])
  }
  let content
  let tail
  if (raw.endsWith('${')) {
    content = raw.slice(1, -2)
    tail = '${'
  } else if (raw.endsWith('`')) {
    content = raw.slice(1, -1)
    tail = '`'
  } else {
    content = raw.slice(1)
    tail = ''
  }
  splitEscapeContent(content, output)
  if (tail) {
    output.push([tail, tail])
  }
  return output
}

function splitRegex(raw) {
  const output = [['/', '/']]
  const match = /^(.*)\/([a-zA-Z]*)$/s.exec(raw)
  let body = match ? match[1] : raw.slice(0, -1)
  const flags = match ? match[2] : ''
  if (body[0] === '/') {
    body = body.slice(1)
  }
  output.push(['regex_pattern', body])
  output.push(['/', '/'])
  if (flags) {
    output.push(['regex_flags', flags])
  }
  return output
}

function classifyIdentifier(node, text) {
  const parent = node.parent
  if (!parent) {
    return 'identifier'
  }
  if (ts.isPropertyAccessExpression(parent) && parent.name === node) {
    return 'property_identifier'
  }
  if (ts.isPropertyAssignment(parent) && parent.name === node) {
    return 'property_identifier'
  }
  if (
    (ts.isMethodDeclaration(parent) ||
      ts.isPropertyDeclaration(parent) ||
      ts.isGetAccessorDeclaration(parent) ||
      ts.isSetAccessorDeclaration(parent)) &&
    parent.name === node
  ) {
    return 'property_identifier'
  }
  if (ts.isShorthandPropertyAssignment(parent) && parent.name === node) {
    return 'shorthand_property_identifier'
  }
  if (ts.isBindingElement(parent) && parent.propertyName === node) {
    return 'property_identifier'
  }
  if (ts.isPropertySignature(parent) && parent.name === node) {
    return 'property_identifier'
  }
  if (ts.isJsxAttribute(parent) && parent.name === node) {
    return 'property_identifier'
  }
  if (ts.isBindingElement(parent) && !parent.propertyName && parent.name === node) {
    if (!parent.dotDotDotToken && parent.parent && ts.isObjectBindingPattern(parent.parent)) {
      return 'shorthand_property_identifier_pattern'
    }
    return 'identifier'
  }
  if (ts.isTypeReferenceNode(parent) && parent.typeName === node) {
    return 'type_identifier'
  }
  if (ts.isQualifiedName(parent)) {
    let top = parent
    while (top.parent && ts.isQualifiedName(top.parent)) {
      top = top.parent
    }
    if (top.parent && ts.isTypeQueryNode(top.parent)) {
      return parent.right === node ? 'property_identifier' : 'identifier'
    }
    return parent.right === node ? 'type_identifier' : 'identifier'
  }
  if (
    (ts.isTypeAliasDeclaration(parent) ||
      ts.isInterfaceDeclaration(parent) ||
      ts.isTypeParameterDeclaration(parent)) &&
    parent.name === node
  ) {
    return 'type_identifier'
  }
  if (ts.isTypePredicateNode(parent) && parent.parameterName === node) {
    return 'identifier'
  }
  if (ts.isExpressionWithTypeArguments(parent) && parent.expression === node) {
    return 'identifier'
  }
  if (ts.isEnumDeclaration(parent) && parent.name === node) {
    return 'type_identifier'
  }
  if (ts.isEnumMember(parent) && parent.name === node) {
    return 'property_identifier'
  }
  if (ts.isFunctionDeclaration(parent) && parent.name === node) {
    return 'identifier'
  }
  if (ts.isFunctionExpression(parent) && parent.name === node) {
    return 'identifier'
  }
  if ((ts.isClassDeclaration(parent) || ts.isClassExpression(parent)) && parent.name === node) {
    return 'type_identifier'
  }
  if (ts.isTypeQueryNode(parent) && parent.exprName === node) {
    return 'identifier'
  }
  if (
    (ts.isImportSpecifier(parent) || ts.isExportSpecifier(parent)) &&
    (parent.name === node || parent.propertyName === node)
  ) {
    return 'identifier'
  }
  if (ts.isTypeNode(parent)) {
    if (ts.isIndexedAccessTypeNode(parent) && (parent.objectType === node || parent.indexType === node)) {
      return 'type_identifier'
    }
    if (
      ts.isArrayTypeNode(parent) ||
      ts.isParenthesizedTypeNode(parent) ||
      ts.isUnionTypeNode(parent) ||
      ts.isIntersectionTypeNode(parent) ||
      (ts.isTypeOperatorNode(parent) && parent.type === node) ||
      ts.isConditionalTypeNode(parent) ||
      ts.isTypeLiteralNode(parent) ||
      ts.isTupleTypeNode(parent) ||
      ts.isOptionalTypeNode(parent) ||
      ts.isRestTypeNode(parent)
    ) {
      return 'type_identifier'
    }
  }
  if (ts.isTupleTypeNode(parent) || (ts.isNamedTupleMember(parent) && parent.type === node)) {
    return 'type_identifier'
  }
  if (
    ts.isConditionalTypeNode(parent) &&
    (parent.trueType === node || parent.falseType === node || parent.checkType === node)
  ) {
    return 'type_identifier'
  }
  if (ts.isMappedTypeNode(parent) && parent.nameType === node) {
    return 'type_identifier'
  }
  if (ts.isInferTypeNode(parent) && parent.typeParameter === node) {
    return 'type_identifier'
  }
  if (text === 'undefined') {
    return 'undefined'
  }
  return 'identifier'
}

function extractLeaves(sourceFile, root) {
  const pieces = []
  const textOf = (node) => sourceFile.text.slice(node.getStart(sourceFile), node.getEnd())

  function visit(node) {
    if (isJSDocNode(node)) {
      return
    }
    const children = node.getChildren(sourceFile)
    if (children.length === 0) {
      const kind = node.kind
      let text
      if (kind === ts.SyntaxKind.JsxText) {
        text = sourceFile.text.slice(node.pos, node.getEnd())
      } else {
        text = textOf(node)
      }
      if (text === '' || kind === ts.SyntaxKind.EndOfFileToken) {
        return
      }
      if (kind === ts.SyntaxKind.JsxText && text.trim() === '') {
        return
      }
      if (
        (kind === ts.SyntaxKind.ExportKeyword || kind === ts.SyntaxKind.DefaultKeyword) &&
        node.parent &&
        node.parent.kind === ts.SyntaxKind.FunctionDeclaration
      ) {
        return
      }
      if (kind === ts.SyntaxKind.StringLiteral) {
        pieces.push(...splitString(text))
        return
      }
      if (
        kind === ts.SyntaxKind.NoSubstitutionTemplateLiteral ||
        kind === ts.SyntaxKind.TemplateHead ||
        kind === ts.SyntaxKind.TemplateMiddle ||
        kind === ts.SyntaxKind.TemplateTail ||
        kind === ts.SyntaxKind.FirstTemplateToken ||
        kind === ts.SyntaxKind.LastTemplateToken
      ) {
        pieces.push(...splitTemplate(text))
        return
      }
      if (kind === ts.SyntaxKind.RegularExpressionLiteral) {
        pieces.push(...splitRegex(text))
        return
      }
      if (
        kind === ts.SyntaxKind.NumericLiteral ||
        kind === ts.SyntaxKind.BigIntLiteral ||
        kind === ts.SyntaxKind.FirstLiteralToken
      ) {
        pieces.push(['number', text])
        return
      }
      if (kind === ts.SyntaxKind.Identifier) {
        let leafType = classifyIdentifier(node, text)
        if (leafType === 'type_identifier' && text === 'const') {
          leafType = 'const'
        }
        pieces.push([leafType, text])
        return
      }
      if (kind === ts.SyntaxKind.PrivateIdentifier) {
        pieces.push(['private_property_identifier', text])
        return
      }
      if (kind === ts.SyntaxKind.JsxText) {
        pieces.push(['jsx_text', text])
        return
      }
      pieces.push([text, text])
      return
    }
    if (ts.isJsxClosingElement(node)) {
      let emittedOpen = false
      for (const child of children) {
        const childText = textOf(child)
        if (!emittedOpen && childText === '<') {
          pieces.push(['</', '</'])
          emittedOpen = true
          continue
        }
        if (emittedOpen && childText === '/' && pieces.length && pieces[pieces.length - 1][0] === '</') {
          continue
        }
        visit(child)
      }
      return
    }
    if (ts.isJsxSelfClosingElement(node)) {
      for (let index = 0; index < children.length; index += 1) {
        const childText = textOf(children[index])
        if (
          childText === '/' &&
          index + 1 < children.length &&
          textOf(children[index + 1]) === '>'
        ) {
          pieces.push(['/>', '/>'])
          index += 1
          continue
        }
        visit(children[index])
      }
      return
    }
    for (const child of children) {
      visit(child)
    }
  }

  visit(root)
  return pieces
}

function canonicalStreams(sourceFile, node) {
  const pieces = extractLeaves(sourceFile, node)
  const exactPieces = pieces.map(([type, text]) => `${type}:${text}`)
  const identifiers = new Map()
  const structuralPieces = pieces.map(([type, text]) => {
    if (type === 'identifier') {
      if (!identifiers.has(text)) {
        identifiers.set(text, identifiers.size)
      }
      return `identifier:$${identifiers.get(text)}`
    }
    return `${type}:${text}`
  })
  return {
    canonical_token: exactPieces.map((piece) => `${Buffer.byteLength(piece, 'utf8')}:${piece}`).join(''),
    canonical_structural: structuralPieces.map((piece) => `${Buffer.byteLength(piece, 'utf8')}:${piece}`).join(''),
    token_count: pieces.length,
  }
}

function extractFunctions(sourceFile) {
  const functions = []
  const lineOf = (position) => sourceFile.getLineAndCharacterOfPosition(position).line + 1
  const byteOffset = (position) => Buffer.byteLength(sourceFile.text.slice(0, position), 'utf8')
  const cleanName = (raw) => {
    const text = raw.split(/\s+/).filter(Boolean).join(' ')
    if (!text) {
      return '<anonymous>'
    }
    if (text.length > 80) {
      return `${text.slice(0, 77)}...`
    }
    return text
  }
  const startOf = (node) => {
    let start = node.getStart(sourceFile)
    if (node.modifiers) {
      for (const modifier of node.modifiers) {
        if (
          modifier.kind === ts.SyntaxKind.ExportKeyword ||
          modifier.kind === ts.SyntaxKind.DefaultKeyword
        ) {
          start = Math.max(start, modifier.getEnd())
        }
      }
      while (start < sourceFile.text.length && /\s/.test(sourceFile.text[start])) {
        start += 1
      }
    }
    return start
  }
  const nameOf = (node) => {
    if (node.name) {
      const name = node.name
      if (ts.isIdentifier(name) || ts.isPrivateIdentifier(name)) {
        return cleanName(name.text)
      }
      return '<anonymous>'
    }
    const parent = node.parent
    if (!parent) {
      return '<anonymous>'
    }
    if (ts.isVariableDeclaration(parent)) {
      const target = parent.name
      if (ts.isIdentifier(target)) {
        return cleanName(target.text)
      }
      const raw = cleanName(sourceFile.text.slice(target.getStart(sourceFile), target.getEnd()))
      if (raw.length <= 40) {
        return raw
      }
    } else if (ts.isPropertyAssignment(parent)) {
      const key = parent.name
      if (ts.isIdentifier(key) || ts.isStringLiteral(key)) {
        return cleanName(key.text)
      }
    } else if (
      ts.isBinaryExpression(parent) &&
      parent.operatorToken.kind === ts.SyntaxKind.EqualsToken
    ) {
      const left = parent.left
      if (ts.isIdentifier(left) || ts.isPropertyAccessExpression(left)) {
        const raw = sourceFile.text.slice(left.getStart(sourceFile), left.getEnd())
        if (raw.length <= 80) {
          return cleanName(raw)
        }
      }
    }
    return '<anonymous>'
  }

  function walk(node, depth) {
    let isRegion = false
    let kind = null
    if (ts.isFunctionDeclaration(node) && node.body) {
      kind = node.asteriskToken ? 'generator_function_declaration' : 'function_declaration'
      isRegion = true
    } else if (ts.isFunctionExpression(node) && node.body && !node.asteriskToken) {
      // tree-sitter emits generator_function for `function*` expressions, which
      // the primary census does not classify as a function region.
      kind = 'function_expression'
      isRegion = true
    } else if (ts.isArrowFunction(node) && node.body) {
      kind = 'arrow_function'
      isRegion = true
    } else if (
      (ts.isMethodDeclaration(node) ||
        ts.isConstructorDeclaration(node) ||
        ts.isGetAccessorDeclaration(node) ||
        ts.isSetAccessorDeclaration(node)) &&
      node.body
    ) {
      kind = 'method_definition'
      isRegion = true
    }
    if (isRegion) {
      const start = startOf(node)
      const end = node.getEnd()
      const streams = canonicalStreams(sourceFile, node)
      functions.push({
        kind,
        name: nameOf(node),
        start_line: lineOf(start),
        end_line: lineOf(end),
        start_byte: byteOffset(start),
        end_byte: byteOffset(end),
        nesting_depth: depth,
        token_count: streams.token_count,
        canonical_token: streams.canonical_token,
        canonical_structural: streams.canonical_structural,
      })
    }
    const childDepth = depth + (isRegion ? 1 : 0)
    ts.forEachChild(node, (child) => walk(child, childDepth))
  }

  walk(sourceFile, 0)
  return functions
}

function scriptKindFor(fileName) {
  return fileName.toLowerCase().endsWith('.tsx') ? ts.ScriptKind.TSX : ts.ScriptKind.TS
}

function summarizeDiagnostics(sourceFile, diagnostics) {
  const lines = []
  const codes = new Set()
  for (const diagnostic of diagnostics) {
    codes.add(diagnostic.code)
    if (typeof diagnostic.start === 'number') {
      lines.push(sourceFile.getLineAndCharacterOfPosition(diagnostic.start).line + 1)
    }
  }
  return {
    count: diagnostics.length,
    lines: [...new Set(lines)].sort((a, b) => a - b).slice(0, 12),
    codes: [...codes].sort((a, b) => a - b).slice(0, 8),
  }
}

function analyzeFile(entry) {
  const fileName = entry.fileName || path.basename(entry.path || 'file.ts')
  try {
    const sourceFile = ts.createSourceFile(
      fileName,
      entry.text,
      ts.ScriptTarget.Latest,
      true,
      scriptKindFor(fileName),
    )
    const diagnostics = sourceFile.parseDiagnostics || []
    if (diagnostics.length > 0) {
      return {
        path: entry.path,
        ok: false,
        diagnostics: summarizeDiagnostics(sourceFile, diagnostics),
      }
    }
    return {
      path: entry.path,
      ok: true,
      functions: extractFunctions(sourceFile),
    }
  } catch (error) {
    return {
      path: entry.path,
      ok: false,
      exception: error && error.name ? String(error.name) : 'Error',
      diagnostics: { count: 0, lines: [], codes: [] },
    }
  }
}

function main() {
  let request
  try {
    request = JSON.parse(fs.readFileSync(0, 'utf8'))
  } catch (error) {
    process.stderr.write(`invalid fallback input JSON: ${error.message}\n`)
    process.exit(1)
  }
  if (!request || !Array.isArray(request.files)) {
    process.stderr.write('fallback input must contain a files array\n')
    process.exit(1)
  }
  const results = request.files.map(analyzeFile)
  process.stdout.write(JSON.stringify({ typescript_version: ts.version, results }))
}

main()
