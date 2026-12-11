#pragma once

#include <QChar>
#include <QList>
#include <QString>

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

} // namespace refgui::session
