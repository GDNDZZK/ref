#pragma once

#include "session/markdown_text.h"

#include <QColor>
#include <QList>
#include <QString>
#include <QStringView>

class QTextDocument;

namespace refgui::session
{

struct MarkdownStyle
{
	QString monoFamily;
	QColor linkColor;
	QColor codeBackground;
	QColor quoteColor;
	QColor markBackground;
};

struct ImportContext
{
	bool cjkEmphasis = true;
	bool mathPlaceholders = true;

	bool operator==(const ImportContext&) const = default;
};

// Locked semantics:
//   cjkEmphasis      = !wholeSource.contains(CjkEmphasisSentinel)
//   mathPlaceholders = !wholeSource.contains(MathPlaceholderOpen) && !wholeSource.contains(MathPlaceholderClose)
ImportContext importContextFor(QStringView wholeSource);

struct InlineMathAnchor
{
	QString tex;
	int start = 0;
	int length = 0;
};

struct InlineImageAnchor
{
	QString src;
	QString alt;
	QString title;
	QString outerHref;
	int start = 0;
	int length = 0;
};

struct ImportResult
{
	QList<InlineMathAnchor> inlineMath;
	int nextBlockNumber = 0;
	QList<InlineImageAnchor> inlineImages{};
};

// Valid definitions in source order, including those outside a rendered cell or segment.
QString imageReferenceDefinitions(QStringView part);

// Clears `document` and imports `markdown` starting at block 0.
ImportResult importMarkdown(
	QTextDocument* document,
	QStringView markdown,
	const MarkdownStyle& style,
	const ImportContext& context);

// Replaces blocks [fromBlockNumber, end), preserving finalized blocks and block numbers before it.
ImportResult appendMarkdown(
	QTextDocument* document,
	int fromBlockNumber,
	QStringView markdown,
	const MarkdownStyle& style,
	const ImportContext& context);

} // namespace refgui::session
