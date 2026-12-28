#pragma once

#include "session/markdown_text.h"

#include <QColor>
#include <QList>
#include <QString>
#include <QMetaType>
#include <QSet>
#include <memory>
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

// Copies through QVariant/QML share the pool for the lifetime of one part revision.
struct ImageReferences
{
	QString definitions;
	std::shared_ptr<QSet<QString>> pool = std::make_shared<QSet<QString>>();

	bool operator==(const ImageReferences& other) const { return definitions == other.definitions; }
	QString source(const QString& text) const { return definitions.isEmpty() ? text : definitions + u'\n' + text; }
};

struct ImportContext
{
	bool cjkEmphasis = true;
	bool mathPlaceholders = true;
	std::shared_ptr<QSet<QString>> previewAttributes{};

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
QList<InlineImageAnchor> imageIndex(const QString& text, const ImageReferences& references);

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

Q_DECLARE_METATYPE(refgui::session::ImageReferences)
