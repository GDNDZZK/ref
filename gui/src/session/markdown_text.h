#pragma once

#include <QChar>
#include <QList>
#include <QString>
#include <QStringView>

class QTextDocument;

namespace refgui::session
{

inline constexpr QChar CjkEmphasisSentinel{0x2CF9};

// Markdown from the model or from a command, made safe to hand to a Qt text item that renders it.
// Rendering must not fetch anything or interpret raw HTML: an image `![alt](src)` becomes the link
// `[alt](src)`, and a `<` that opens a tag or comment is escaped so that it shows as text. Inline
// LaTeX formulas (`$...$`, `$$...$$`, `\(...\)`) outside code are converted to readable Unicode
// math notation. May also insert `CjkEmphasisSentinel` (`U+2CF9`) adjacent to `*` / `~~` runs for
// CJK-friendly flanking; callers displaying the result via `QTextDocument::setMarkdown` must strip
// it with `stripCjkEmphasisSentinel` (handled automatically by `ProseText`'s `CjkEmphasisCleaner`).
// Code is left as it is: spans, fenced blocks (``` and ~~~, also one that is not closed yet) and
// indented blocks.
QString markdownForDisplay(const QString& markdown);

struct InlineMathSpan
{
	QString tex;
	QString fallbackMarkdown;
	QString marker;
};

struct PreparedInlineMath
{
	QString markedMarkdown;
	QList<InlineMathSpan> spans;
};

// Extracts inline LaTeX formulas outside code blocks/spans and replaces them in
// `markedMarkdown` with Private Use Area sentinel markers so QTextDocument offsets can
// be located unambiguously against `markdownForDisplay(markdown)`.
PreparedInlineMath prepareInlineMath(const QString& markdown);

// Strips CjkEmphasisSentinel from `document` in a single edit block unless `sourceMarkdown`
// itself contained the sentinel.
void stripCjkEmphasisSentinel(QTextDocument* document, const QString& sourceMarkdown);

inline constexpr QChar MathPlaceholderOpen{0xE000};
inline constexpr QChar MathPlaceholderClose{0xE001};
inline constexpr char16_t MathPlaceholderDigitBase = 0xE010; // 4-bit nibbles, LSB first (nibble + DigitBase)

struct InlineMathToken
{
	QString tex;
	QString fallback; // latexToUnicode(tex), without Markdown escaping
};

struct PreparedMarkdown
{
	QString text;
	QList<InlineMathToken> inlineMath;
};

// Operates outside fenced code, indented code, and code spans:
// 1) replaces inline math with PUA placeholders when `mathPlaceholders` is true;
// 2) injects CJK emphasis sentinels when `cjkEmphasis` is true.
PreparedMarkdown prepareMarkdown(QStringView markdown, bool cjkEmphasis, bool mathPlaceholders);

} // namespace refgui::session
