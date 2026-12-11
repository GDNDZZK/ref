import { describe, expect, it } from 'vitest'
import { MathSplitter } from './mathSplitter.ts'
import type { MathEvent } from './mathSplitter.ts'

function render(events: MathEvent[]): string {
  return events
    .map((event) => {
      if (event.type === 'mathOpened') return '[math]'
      if (event.type === 'mathClosed') return '[/math]'
      return event.text
    })
    .join('')
}

function splitWhole(input: string): string {
  const splitter = new MathSplitter()
  return render(splitter.feed(input)) + render(splitter.finish())
}

function splitPerCharacter(input: string): string {
  const splitter = new MathSplitter()
  let out = ''
  for (const ch of input) out += render(splitter.feed(ch))
  return out + render(splitter.finish())
}

const cases: [string, string, string][] = [
  ['plain prose', 'Hello\n\nworld', 'Hello\n\nworld'],
  ['single-line $$', 'Before\n\n$$E = mc^2$$\n\nAfter', 'Before[math]E = mc^2[/math]After'],
  ['single-line \\[\\]', 'Before\n\n\\[a + b = c\\]\n\nAfter', 'Before[math]a + b = c[/math]After'],
  [
    'multi-line $$',
    'Intro:\n$$\n\\begin{aligned}\na &= b \\\\\nc &= d\n\\end{aligned}\n$$\nTail',
    'Intro:[math]\\begin{aligned}\na &= b \\\\\nc &= d\n\\end{aligned}[/math]Tail',
  ],
  ['consecutive math blocks', '$$a = 1$$\n\n$$b = 2$$', '[math]a = 1[/math][math]b = 2[/math]'],
  ['single-line $$ with trailing text stays prose', '$$E = mc^2$$ inline note', '$$E = mc^2$$ inline note'],
  [
    'unclosed $$text abandoned at blank line',
    'Before\n\n$$not math\n\nAfter',
    'Before\n\n$$not math\n\nAfter',
  ],
  ['unclosed $$text abandoned at EOF', 'Before\n\n$$not math', 'Before\n\n$$not math'],
  ['four spaces indented $$ stays prose', '    $$x^2$$', '    $$x^2$$'],
  ['tab indented $$ stays prose', '\t$$x^2$$', '\t$$x^2$$'],
  ['blockquote math stays prose', '> $$x^2$$', '> $$x^2$$'],
  ['same-line opener and multi-line body', '$$a + b\n+ c$$', '[math]a + b\n+ c[/math]'],
  ['escaped closing delimiter does not close prematurely', '$$a \\$$ b$$', '[math]a \\$$ b[/math]'],
]

describe('MathSplitter', () => {
  it.each(cases)('splits %s', (_name, input, expected) => {
    expect(splitWhole(input)).toBe(expected)
  })

  it.each(cases)('splits %s one character at a time', (_name, input, expected) => {
    expect(splitPerCharacter(input)).toBe(expected)
  })

  it('releases plain prose immediately before newline and holds potential openers', () => {
    const splitter = new MathSplitter()
    expect(render(splitter.feed('Hello'))).toBe('Hello')
    expect(render(splitter.feed('\n$'))).toBe('')
    expect(render(splitter.feed('$\n'))).toBe('[math]')
    expect(render(splitter.feed('x = 1\n'))).toBe('x = 1')
    expect(render(splitter.feed('$$'))).toBe('')
    expect(render(splitter.finish())).toBe('[/math]')
  })
})
