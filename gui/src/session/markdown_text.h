#pragma once

#include <QString>
#include <QList>

namespace refgui::session
{

// Markdown from the model or from a command, made safe to hand to a Qt text item that renders it.
// Rendering must not fetch anything or interpret raw HTML: an image `![alt](src)` becomes the link
// `[alt](src)`, and a `<` that opens a tag or comment is escaped so that it shows as text. Inline
// LaTeX formulas (`$...$`, `$$...$$`, `\(...\)`) outside code are converted to readable Unicode
// math notation. Code is left as it is: spans, fenced blocks (``` and ~~~, also one that is not
// closed yet) and indented blocks.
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

} // namespace refgui::session
