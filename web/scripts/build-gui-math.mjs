import fs from 'node:fs'
import { createRequire } from 'node:module'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import ts from 'typescript'

const scriptDir = path.dirname(fileURLToPath(import.meta.url))
const webDir = path.resolve(scriptDir, '..')
const virtualEntryId = '\0ref-gui-math-entry.js'

function parseArgs(argv) {
  let output = ''
  for (let i = 0; i < argv.length; ++i) {
    const arg = argv[i]
    if (!arg.startsWith('-') && output === '') {
      output = path.resolve(arg)
      continue
    }
    throw new Error(`Unexpected argument: ${arg}`)
  }
  if (output === '') {
    throw new Error('Usage: node build-gui-math.mjs <output-path>')
  }
  return { output }
}

const ES2016_LETTER_DIGIT_RANGE =
  'A-Za-z0-9\\u00C0-\\u024F\\u0370-\\u1FFF\\u2E80-\\u9FFF\\uAC00-\\uD7AF\\uF900-\\uFAFF'

function downlevelUnicodePropertyEscapes(code) {
  const lowered = code.replaceAll('\\p{L}\\p{N}', ES2016_LETTER_DIGIT_RANGE)
  if (/\\[pP]\{[^}]+\}/.test(lowered)) {
    throw new Error('Unhandled Unicode property escape (\\p{...}/\\P{...}) remains for QJSEngine')
  }
  return lowered
}

async function loadRolldown() {
  const requireFromWeb = createRequire(path.join(webDir, 'package.json'))
  const viteEntryPath = requireFromWeb.resolve('vite')
  const requireFromVite = createRequire(viteEntryPath)
  const rolldownPath = requireFromVite.resolve('rolldown')
  const mod = await import(pathToFileURL(rolldownPath).href)
  return mod.rolldown
}

function buildVirtualEntrySource() {
  return [
    "import { mathjax } from 'mathjax-full/js/mathjax.js'",
    "import { TeX } from 'mathjax-full/js/input/tex.js'",
    "import { AllPackages } from 'mathjax-full/js/input/tex/AllPackages.js'",
    "import { SVG } from 'mathjax-full/js/output/svg.js'",
    "import { liteAdaptor } from 'mathjax-full/js/adaptors/liteAdaptor.js'",
    "import { RegisterHTMLHandler } from 'mathjax-full/js/handlers/html.js'",
    '',
    'var adaptor = liteAdaptor()',
    'RegisterHTMLHandler(adaptor)',
    '',
    'var texJax = new TeX({',
    '  packages: AllPackages,',
    '  formatError: function (_jax, err) {',
    '    throw err',
    '  },',
    '})',
    'var svgJax = new SVG({',
    "  fontCache: 'local',",
    '})',
    "var html = mathjax.document('', {",
    '  InputJax: texJax,',
    '  OutputJax: svgJax,',
    '})',
    '',
    'globalThis.RefMath = {',
    '  renderSvg: function (tex, display) {',
    '    try {',
    '      var node = html.convert(String(tex), { display: !!display })',
    '      var svgStr = adaptor.innerHTML(node)',
    "      if (!svgStr || svgStr.indexOf('<svg') === -1) {",
    "        return { ok: false, error: 'MathJax returned empty SVG' }",
    '      }',
    '      return { ok: true, svg: svgStr }',
    '    } catch (err) {',
    '      return {',
    '        ok: false,',
    '        error: err && err.message ? String(err.message) : String(err),',
    '      }',
    '    }',
    '  },',
    '}',
    '',
  ].join('\n')
}

async function bundleMathJax() {
  const rolldown = await loadRolldown()
  const virtualSource = buildVirtualEntrySource()
  const virtualPlugin = {
    name: 'ref-gui-math-virtual-entry',
    resolveId(source) {
      if (source === virtualEntryId) {
        return virtualEntryId
      }
      return null
    },
    load(id) {
      if (id === virtualEntryId) {
        return virtualSource
      }
      return null
    },
  }

  const bundle = await rolldown({
    input: virtualEntryId,
    cwd: webDir,
    platform: 'browser',
    plugins: [virtualPlugin],
  })
  try {
    const generated = await bundle.generate({
      format: 'iife',
      minify: false,
      comments: { legal: false },
    })
    const chunk = generated.output.find((item) => item.type === 'chunk')
    if (!chunk) {
      throw new Error('Rolldown did not emit a JS chunk')
    }
    return chunk.code
  } finally {
    await bundle.close()
  }
}

function transpileForQjsEngine(code) {
  const result = ts.transpileModule(code, {
    compilerOptions: {
      target: ts.ScriptTarget.ES5,
      allowJs: true,
      removeComments: true,
      ignoreDeprecations: '6.0',
    },
    reportDiagnostics: true,
  })
  const errors = (result.diagnostics ?? []).filter((d) => d.category === ts.DiagnosticCategory.Error)
  if (errors.length > 0) {
    const summary = errors
      .slice(0, 5)
      .map((d) => ts.flattenDiagnosticMessageText(d.messageText, '\n'))
      .join('\n')
    throw new Error(`Failed to transpile MathJax bundle to ES5:\n${summary}`)
  }
  return downlevelUnicodePropertyEscapes(result.outputText)
}

async function main() {
  const { output } = parseArgs(process.argv.slice(2))
  const bundled = await bundleMathJax()
  const es5 = transpileForQjsEngine(bundled)
  fs.mkdirSync(path.dirname(output), { recursive: true })
  const tmpOutput = `${output}.tmp.${process.pid}`
  fs.writeFileSync(tmpOutput, es5, 'utf8')
  fs.renameSync(tmpOutput, output)
}

await main()
