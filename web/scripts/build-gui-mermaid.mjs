import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import ts from 'typescript'

const scriptDir = path.dirname(fileURLToPath(import.meta.url))
const defaultInput = path.resolve(scriptDir, '../node_modules/pele/dist/pele.global.js')

function parseArgs(argv) {
  let input = defaultInput
  let output = ''
  for (let i = 0; i < argv.length; ++i) {
    const arg = argv[i]
    if (arg === '--input' && i + 1 < argv.length) {
      input = path.resolve(argv[++i])
      continue
    }
    if (!arg.startsWith('-') && output === '') {
      output = path.resolve(arg)
      continue
    }
    throw new Error(`Unexpected argument: ${arg}`)
  }
  if (output === '') {
    throw new Error('Usage: node build-gui-mermaid.mjs <output-path> [--input <pele.global.js>]')
  }
  return { input, output }
}

// Qt 6 QJSEngine implements ES2016 and rejects ES2018 Unicode property escapes (\p{L}, \p{N}) in RegExp.
const ES2016_LETTER_DIGIT_RANGE =
  'A-Za-z0-9\\u00C0-\\u024F\\u0370-\\u1FFF\\u2E80-\\u9FFF\\uAC00-\\uD7AF\\uF900-\\uFAFF'

function downlevelUnicodePropertyEscapes(code) {
  const lowered = code.replaceAll('\\p{L}\\p{N}', ES2016_LETTER_DIGIT_RANGE)
  if (/\\[pP]\{[^}]+\}/.test(lowered)) {
    throw new Error('Unhandled Unicode property escape (\\p{...}/\\P{...}) remains for QJSEngine')
  }
  return lowered
}

// QJSEngine V4 miscompiles \ud800-\udfff inside /u character classes, matching valid
// surrogate pairs and dropping only the low surrogate to leave lone high surrogates.
function stripUnicodeSurrogateRange(code) {
  const stripped = code.replace(/\\u[dD]800-\\u[dD][fF][fF][fF]/g, '')
  if (/\\u\{?[dD]800\}?-\\u\{?[dD][fF][fF][fF]\}?/.test(stripped)) {
    throw new Error('Unhandled surrogate range (\\ud800-\\udfff) remains for QJSEngine')
  }
  return stripped
}

function main() {
  const { input, output } = parseArgs(process.argv.slice(2))
  const source = fs.readFileSync(input, 'utf8')
  const result = ts.transpileModule(source, {
    compilerOptions: {
      target: ts.ScriptTarget.ES2016,
      allowJs: true,
    },
    reportDiagnostics: true,
  })
  const errors = (result.diagnostics ?? []).filter((d) => d.category === ts.DiagnosticCategory.Error)
  if (errors.length > 0) {
    const summary = errors
      .slice(0, 5)
      .map((d) => ts.flattenDiagnosticMessageText(d.messageText, '\n'))
      .join('\n')
    throw new Error(`Failed to transpile ${input} to ES2016:\n${summary}`)
  }
  const es2016 = stripUnicodeSurrogateRange(downlevelUnicodePropertyEscapes(result.outputText))
  fs.mkdirSync(path.dirname(output), { recursive: true })
  const tmpOutput = `${output}.tmp.${process.pid}`
  fs.writeFileSync(tmpOutput, es2016, 'utf8')
  fs.renameSync(tmpOutput, output)
}

main()
