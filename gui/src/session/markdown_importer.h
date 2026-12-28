#pragma once

#include "session/markdown_text.h"

#include <QColor>
#include <QList>
#include <QString>
#include <QMetaType>
#include <memory>
#include <QStringView>
#include <QTextFormat>

class QTextDocument;

namespace refgui::session
{

inline constexpr int TaskMarkProperty = QTextFormat::UserProperty + 1;

struct MarkdownStyle
{
	QString monoFamily;
	QColor linkColor;
	QColor codeBackground;
	QColor quoteColor;
	QColor markBackground;
	bool embedCodeBlocks = false;
};

struct ImageReferencePool;
struct PreviewSource;

struct ImageReferenceStats
{
	quint64 collections = 0;
	quint64 collectionBytes = 0;
	quint64 localParseBytes = 0;
	quint64 indexCalls = 0;
	quint64 definitionBinds = 0;
	quint64 definitionDigests = 0;
	quint64 webAddressParses = 0;
};

// Copies through QVariant/QML share the pool for the lifetime of one part revision.
struct ImageReferences
{
	ImageReferences();
	ImageReferences(const QString& part, const QString& revision);

	std::shared_ptr<ImageReferencePool> pool;
	QString revision;

	bool operator==(const ImageReferences& other) const { return revision == other.revision; }
	QString source(const QString& text) const { return text; }
	ImageReferenceStats stats() const;
};

struct ImportContext
{
	bool cjkEmphasis = true;
	bool mathPlaceholders = true;
	std::shared_ptr<ImageReferencePool> previewAttributes{};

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
	std::shared_ptr<const PreviewSource> boundSource{};
};

// On the model/document thread only, like the part's reference pool.
bool isWebImageSource(const InlineImageAnchor& anchor, const ImportContext& context);

struct CodeAnchor
{
	int start = 0;
	QString text;
};

struct ImportResult
{
	QList<InlineMathAnchor> inlineMath;
	int nextBlockNumber = 0;
	QList<InlineImageAnchor> inlineImages{};
	QList<CodeAnchor> codeBlocks{};
};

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
