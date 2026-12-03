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
  fs.mkdirSync(path.dirname(output), { recursive: true })
  const tmpOutput = `${output}.tmp.${process.pid}`
  fs.writeFileSync(tmpOutput, result.outputText, 'utf8')
  fs.renameSync(tmpOutput, output)
}

main()
