#include "session/markdown_importer.h"
#include "session/preview_image.h"

#include <QByteArray>
#include <QCoreApplication>
#include <QFont>
#include <QSet>
#include <QTextBlock>
#include <QTextBlockFormat>
#include <QTextCharFormat>
#include <QTextCursor>
#include <QTextDocument>
#include <QTextLength>
#include <QTextList>
#include <QTextListFormat>
#include <QTextTable>
#include <QTextTableCell>
#include <QTextTableFormat>
#include <QUrl>
#include <QtGlobal>

#include <array>
#include <cstddef>
#include <cstdint>
#include <limits>
#include <optional>
#include <utility>

#include "md4c.h"

extern "C" {
#include "entity.h"
}

using namespace Qt::StringLiterals;

namespace refgui::session
{

struct PreviewSource
{
	const QString src;
	const QString digest;
	// Memoize only on the model/document thread. Gallery-only bindings never need a QUrl.
	mutable std::optional<bool> webAddress{};

	bool matches(const QString& address) const
	{
		return src.size() == address.size() && src.constData() == address.constData();
	}
};

QString previewId(const QString& messageId, int partIndex, const InlineImageAnchor& anchor)
{
	const auto& source = anchor.boundSource;
	if(source && source->matches(anchor.src))
	{
		return previewPart(messageId, partIndex) + u':' + source->digest;
	}
	return previewId(messageId, partIndex, anchor.src);
}

struct ReferenceValue
{
	QString src;
	QString title;
	std::shared_ptr<const PreviewSource> boundSource;
};

using ReferenceValues = QList<std::optional<ReferenceValue>>;

// Confined to the model/document thread. The dictionary borrows bytes from backing,
// which is filled once and destroyed after the dictionary.
struct ImageReferencePool
{
	explicit ImageReferencePool(const QString& source) : part(source) {}

	enum class State { Pending, Ready, Failed };
	State state = State::Pending;
	QString part;
	QByteArray backing;
	std::unique_ptr<MD_REF_TABLE, decltype(&md_free_ref_table)> table{nullptr, md_free_ref_table};
	ReferenceValues values;
	QSet<QString> attributes;
	ImportContext allowed;
	ImageReferenceStats stats;

	bool ensureReady();
};

bool isWebImageSource(const InlineImageAnchor& anchor, const ImportContext& context)
{
	const auto& source = anchor.boundSource;
	const bool bound = source && source->matches(anchor.src);
	if(bound && source->webAddress.has_value())
	{
		return *source->webAddress;
	}

	if(context.previewAttributes)
	{
		++context.previewAttributes->stats.webAddressParses;
	}
	const QUrl url(anchor.src, QUrl::StrictMode);
	const bool web = url.isValid() && !url.host().isEmpty() && url.userInfo().isEmpty()
	                 && (url.scheme() == u"https" || url.scheme() == u"http");
	if(bound)
	{
		source->webAddress = web;
	}
	return web;
}

ImageReferences::ImageReferences() : ImageReferences({}, {}) {}

ImageReferences::ImageReferences(const QString& part, const QString& version)
	: pool(std::make_shared<ImageReferencePool>(part)), revision(version)
{
}

ImageReferenceStats ImageReferences::stats() const
{
	return pool->stats;
}

namespace
{

constexpr unsigned ParserFlags =
	MD_FLAG_TABLES
	| MD_FLAG_STRIKETHROUGH
	| MD_FLAG_TASKLISTS
	| MD_FLAG_PERMISSIVEURLAUTOLINKS
	// Inline raw HTML is parsed so whitelisted tags can format (planRawHtml); it is never rendered as HTML.
	| MD_FLAG_NOHTMLBLOCKS;

constexpr qreal BlockQuoteIndent = 20.0;
constexpr qreal TableBorderWidth = 1.0;
constexpr qreal TableCellPadding = 4.0;
constexpr uint32_t MaxUnicodeCodePoint = 0x10FFFFu;
constexpr uint32_t SurrogateStart = 0xD800u;
constexpr uint32_t SurrogateEnd = 0xDFFFu;
constexpr char16_t ReplacementChar = 0xFFFD;
constexpr char16_t HardLineBreakChar = 0x2028;

// Attribute-free inline tags: <b> <strong> <i> <em> <u> <ins> <s> <del> <sup> <sub> <code> <kbd> <mark>
// (exactly "<name>" / "</name>", any letter case) format their content when they open and close in the
// same container (block and Markdown span); <br>, <br/>, <br /> break the line. Anything else stays text.
enum class InlineTag : quint8
{
	Bold,
	Italic,
	Underline,
	Strike,
	Superscript,
	Subscript,
	Code,
	Kbd,
	Mark,
};

struct InlineTagName
{
	QStringView name;
	InlineTag tag;
};

constexpr std::array InlineTagNames{
	InlineTagName{u"b", InlineTag::Bold},
	InlineTagName{u"strong", InlineTag::Bold},
	InlineTagName{u"i", InlineTag::Italic},
	InlineTagName{u"em", InlineTag::Italic},
	InlineTagName{u"u", InlineTag::Underline},
	InlineTagName{u"ins", InlineTag::Underline},
	InlineTagName{u"s", InlineTag::Strike},
	InlineTagName{u"del", InlineTag::Strike},
	InlineTagName{u"sup", InlineTag::Superscript},
	InlineTagName{u"sub", InlineTag::Subscript},
	InlineTagName{u"code", InlineTag::Code},
	InlineTagName{u"kbd", InlineTag::Kbd},
	InlineTagName{u"mark", InlineTag::Mark},
};

struct TagToken
{
	qsizetype nameIndex = 0; // into InlineTagNames; closing tags must repeat the same name
	bool closing = false;
};

enum class RawHtmlRole : quint8
{
	Literal,
	LineBreak,
	Open,
	Close,
};

struct RawHtmlPlan
{
	RawHtmlRole role = RawHtmlRole::Literal;
	InlineTag tag = InlineTag::Bold; // meaningful for Open and Close only
};

struct ListLevel
{
	QTextListFormat format;
	QTextList* list = nullptr;
};

struct ListItemState
{
	char taskMark = 0;
	bool firstBlockUsed = false;
	bool hasAnyChildBlock = false;
	bool inImplicitTightPara = false;
};

QString decodeNumericEntity(const char* text, MD_SIZE size)
{
	const bool isHex = size >= 5 && (text[2] == 'x' || text[2] == 'X');
	const MD_SIZE startIdx = isHex ? 3u : 2u;
	const uint32_t base = isHex ? 16u : 10u;

	uint32_t codepoint = 0;
	bool overflow = false;
	bool hasDigit = false;
	for(MD_SIZE i = startIdx; i + 1 < size; ++i)
	{
		const char c = text[i];
		uint32_t digit = 0;
		if(c >= '0' && c <= '9')
		{
			digit = static_cast<uint32_t>(c - '0');
		}
		else if(isHex && c >= 'a' && c <= 'f')
		{
			digit = static_cast<uint32_t>(c - 'a' + 10);
		}
		else if(isHex && c >= 'A' && c <= 'F')
		{
			digit = static_cast<uint32_t>(c - 'A' + 10);
		}
		else
		{
			return QString::fromUtf8(text, static_cast<qsizetype>(size));
		}

		hasDigit = true;
		if(codepoint > (MaxUnicodeCodePoint - digit) / base)
		{
			overflow = true;
			break;
		}
		codepoint = codepoint * base + digit;
	}

	if(!hasDigit)
	{
		return QString::fromUtf8(text, static_cast<qsizetype>(size));
	}
	if(overflow || codepoint == 0 || codepoint > MaxUnicodeCodePoint
	   || (codepoint >= SurrogateStart && codepoint <= SurrogateEnd))
	{
		return QString(QChar(ReplacementChar));
	}
	const char32_t ucs4 = static_cast<char32_t>(codepoint);
	return QString::fromUcs4(&ucs4, 1);
}

QString decodeEntity(const char* text, MD_SIZE size)
{
	if(size >= 4 && text[0] == '&' && text[1] == '#' && text[size - 1] == ';')
	{
		return decodeNumericEntity(text, size);
	}

	const ENTITY* ent = entity_lookup(text, static_cast<size_t>(size));
	if(ent == nullptr)
	{
		return QString::fromUtf8(text, static_cast<qsizetype>(size));
	}

	QString out;
	const char32_t first = static_cast<char32_t>(ent->codepoints[0]);
	out += QString::fromUcs4(&first, 1);
	if(ent->codepoints[1] != 0)
	{
		const char32_t second = static_cast<char32_t>(ent->codepoints[1]);
		out += QString::fromUcs4(&second, 1);
	}
	return out;
}

QString resolveAttribute(const MD_ATTRIBUTE& attr)
{
	if(attr.text == nullptr || attr.size == 0)
	{
		return {};
	}
	QString out;
	for(MD_SIZE i = 0; attr.substr_offsets[i] < attr.size; ++i)
	{
		const MD_OFFSET segStart = attr.substr_offsets[i];
		const MD_OFFSET segEnd = attr.substr_offsets[i + 1];
		const MD_SIZE segLen = segEnd - segStart;
		switch(attr.substr_types[i])
		{
		case MD_TEXT_ENTITY:
			out += decodeEntity(attr.text + segStart, segLen);
			break;
		case MD_TEXT_NULLCHAR:
			out += QChar(ReplacementChar);
			break;
		default:
			out += QString::fromUtf8(attr.text + segStart, static_cast<qsizetype>(segLen));
			break;
		}
	}
	return out;
}

// Never unwind through md4c: its cleanup runs on negative callback results.
template<class F>
int guarded(F callback) noexcept
{
	try
	{
		return callback();
	}
	catch(...)
	{
		return -1;
	}
}

struct ReferenceBindings
{
	explicit ReferenceBindings(ImageReferencePool* shared) : pool(shared) {}

	ImageReferencePool* pool;
	ReferenceValues local;
	QSet<QString> attributes;

	QString imageAttribute(const MD_ATTRIBUTE& attr)
	{
		auto& intern = pool ? pool->attributes : attributes;
		return *intern.insert(resolveAttribute(attr));
	}

	int bind(int index, const MD_ATTRIBUTE& dest, const MD_ATTRIBUTE& title)
	{
		if(index < local.size())
		{
			return -1;
		}
		if(pool)
		{
			++pool->stats.definitionBinds;
		}
		ReferenceValue value{imageAttribute(dest), imageAttribute(title), {}};
		if(!value.src.isEmpty())
		{
			const QByteArray digest = QCryptographicHash::hash(value.src.toUtf8(), QCryptographicHash::Sha256).toHex();
			value.boundSource = std::make_shared<PreviewSource>(PreviewSource{value.src, QString::fromLatin1(digest)});
			if(pool)
			{
				++pool->stats.definitionDigests;
			}
		}
		local.resize(index); // Duplicate or shadowed definitions leave holes.
		local.append(std::optional<ReferenceValue>{std::move(value)});
		return 0;
	}

	const ReferenceValue* lookup(int slot) const
	{
		if(!slot || (slot > 0 && !pool))
		{
			return nullptr;
		}
		const auto& values = slot > 0 ? pool->values : local;
		const int index = slot > 0 ? slot - 1 : -(slot + 1);
		return index < values.size() && values.at(index) ? &*values.at(index) : nullptr;
	}

	std::optional<QString> href(const MD_SPAN_A_DETAIL& detail)
	{
		if(!detail.ref_slot)
		{
			return imageAttribute(detail.href);
		}
		if(const auto* value = lookup(detail.ref_slot))
		{
			return value->src;
		}
		return std::nullopt;
	}

	bool image(const MD_SPAN_IMG_DETAIL& detail, InlineImageAnchor& anchor)
	{
		if(!detail.ref_slot)
		{
			anchor.src = imageAttribute(detail.src);
			anchor.title = imageAttribute(detail.title);
			return true;
		}
		const auto* value = lookup(detail.ref_slot);
		if(!value)
		{
			return false;
		}
		anchor.src = value->src;
		anchor.title = value->title;
		anchor.boundSource = value->boundSource;
		return true;
	}
};

template<class State>
int bindReference(int index, const MD_ATTRIBUTE* dest, const MD_ATTRIBUTE* title, void* data)
{
	return guarded([&] { return static_cast<State*>(data)->bindings.bind(index, *dest, *title); });
}

bool parseLocal(const QByteArray& utf8, MD_PARSER& parser, void* data, ImageReferencePool* pool)
{
	if(!std::in_range<MD_SIZE>(utf8.size()))
	{
		return false;
	}
	parser.flags = ParserFlags;
	if(pool)
	{
		parser.shared_refs = pool->table.get();
		pool->stats.localParseBytes += static_cast<quint64>(utf8.size());
	}
	return md_parse(utf8.constData(), static_cast<MD_SIZE>(utf8.size()), &parser, data) == 0;
}

} // namespace

bool ImageReferencePool::ensureReady()
{
	if(state != State::Pending)
	{
		return state == State::Ready;
	}
	if(!part.contains(u"]:"))
	{
		state = State::Ready;
		return true;
	}
	state = State::Failed;
	backing = part.toUtf8();
	if(!std::in_range<MD_SIZE>(backing.size()))
	{
		return false;
	}

	struct Collector
	{
		ReferenceBindings bindings;
		ImportContext allowed{};
		bool failed = false;
	} collector{ReferenceBindings(this)};
	MD_REF_TABLE* collected = nullptr;
	MD_PARSER parser{};
	parser.flags = ParserFlags & ~static_cast<unsigned>(MD_FLAG_NOHTMLBLOCKS);
	parser.enter_block = parser.leave_block = [](MD_BLOCKTYPE, void*, void*) { return 0; };
	parser.collect_refs = &collected;
	parser.bind_ref = &bindReference<Collector>;
	parser.ref_definition_line = [](const MD_CHAR* line, MD_SIZE size, void* data) {
		auto& result = *static_cast<Collector*>(data);
		const int status = guarded([&] {
			const auto flags = importContextFor(QString::fromUtf8(line, size));
			result.allowed.cjkEmphasis = result.allowed.cjkEmphasis && flags.cjkEmphasis;
			result.allowed.mathPlaceholders = result.allowed.mathPlaceholders && flags.mathPlaceholders;
			return 0;
		});
		result.failed = result.failed || status != 0;
	};
	++stats.collections;
	stats.collectionBytes += static_cast<quint64>(backing.size());
	const int rc = md_parse(backing.constData(), static_cast<MD_SIZE>(backing.size()), &parser, &collector);
	if(rc != 0 || collector.failed)
	{
		md_free_ref_table(collected);
		return false;
	}
	table.reset(collected);
	values = std::move(collector.bindings.local);
	allowed = collector.allowed;
	state = State::Ready;
	return true;
}

namespace
{

ImportContext previewContextFor(QStringView text, const std::shared_ptr<ImageReferencePool>& pool)
{
	ImportContext context = importContextFor(text);
	context.cjkEmphasis = context.cjkEmphasis && pool->allowed.cjkEmphasis;
	context.mathPlaceholders = context.mathPlaceholders && pool->allowed.mathPlaceholders;
	context.previewAttributes = pool;
	return context;
}

std::optional<qsizetype> decodeMathIndex(QStringView digits)
{
	if(digits.isEmpty())
	{
		return std::nullopt;
	}
	quint64 index = 0;
	int shift = 0;
	for(const QChar ch : digits)
	{
		const char16_t code = ch.unicode();
		if(code < MathPlaceholderDigitBase || code > MathPlaceholderDigitBase + 0xF)
		{
			return std::nullopt;
		}
		if(shift >= 60)
		{
			return std::nullopt;
		}
		index |= static_cast<quint64>(code - MathPlaceholderDigitBase) << shift;
		shift += 4;
	}
	if(index > static_cast<quint64>(std::numeric_limits<qsizetype>::max()))
	{
		return std::nullopt;
	}
	return static_cast<qsizetype>(index);
}

Qt::Alignment alignmentFor(MD_ALIGN align)
{
	switch(align)
	{
	case MD_ALIGN_LEFT:
		return Qt::AlignLeft;
	case MD_ALIGN_CENTER:
		return Qt::AlignCenter;
	case MD_ALIGN_RIGHT:
		return Qt::AlignRight;
	default:
		return {};
	}
}

bool matchesAsciiLower(QStringView input, QStringView lowerName)
{
	if(input.size() != lowerName.size())
	{
		return false;
	}
	for(qsizetype i = 0; i < input.size(); ++i)
	{
		char16_t ch = input.at(i).unicode();
		if(ch >= u'A' && ch <= u'Z')
		{
			ch = static_cast<char16_t>(ch - u'A' + u'a');
		}
		if(ch != lowerName.at(i).unicode())
		{
			return false;
		}
	}
	return true;
}

bool isBareBreakTag(QStringView html)
{
	if(html.size() < 4 || !matchesAsciiLower(html.first(3), u"<br"))
	{
		return false;
	}
	QStringView rest = html.sliced(3);
	while(!rest.isEmpty() && (rest.front() == u' ' || rest.front() == u'\t'))
	{
		rest = rest.sliced(1);
	}
	return rest == u">" || rest == u"/>";
}

std::optional<TagToken> parseInlineTag(QStringView html)
{
	if(html.size() < 3 || !html.startsWith(u'<') || !html.endsWith(u'>'))
	{
		return std::nullopt;
	}
	QStringView name = html.sliced(1, html.size() - 2);
	const bool closing = name.startsWith(u'/');
	if(closing)
	{
		name = name.sliced(1);
	}
	for(std::size_t i = 0; i < InlineTagNames.size(); ++i)
	{
		if(matchesAsciiLower(name, InlineTagNames[i].name))
		{
			return TagToken{static_cast<qsizetype>(i), closing};
		}
	}
	return std::nullopt;
}

struct PendingTag
{
	qsizetype planIndex = 0;
	qsizetype nameIndex = 0;
};

// First md4c pass: decides the role of every MD_TEXT_HTML callback before anything is written,
// because an opening tag only formats when its closing tag follows in the same container.
struct RawHtmlPlanner
{
	QList<RawHtmlPlan> plans;
	QList<QList<PendingTag>> frames{QList<PendingTag>{}};
	// md4c emits "\n" between lines of a multi-line HTML span; the next chunk continues that span.
	bool lastWasHtmlLineBreak = false;

	void openContainer() { frames.append(QList<PendingTag>{}); }
	void closeContainer() { frames.removeLast(); }

	void onText(MD_TEXTTYPE type, const MD_CHAR* text, MD_SIZE size)
	{
		if(size == 0)
		{
			return;
		}
		const bool isHtmlLineBreak = (type == MD_TEXT_HTML && size == 1 && text[0] == '\n');
		const bool continuesSpan = std::exchange(lastWasHtmlLineBreak, isHtmlLineBreak);
		if(type != MD_TEXT_HTML)
		{
			return;
		}

		const qsizetype planIndex = plans.size();
		plans.append(RawHtmlPlan{});
		if(isHtmlLineBreak || continuesSpan)
		{
			return;
		}

		const QString html = QString::fromUtf8(text, static_cast<qsizetype>(size));
		if(isBareBreakTag(html))
		{
			plans[planIndex].role = RawHtmlRole::LineBreak;
			return;
		}

		const std::optional<TagToken> token = parseInlineTag(html);
		if(!token)
		{
			return;
		}

		QList<PendingTag>& frame = frames.last();
		if(!token->closing)
		{
			frame.append(PendingTag{planIndex, token->nameIndex});
			return;
		}

		for(qsizetype k = frame.size() - 1; k >= 0; --k)
		{
			if(frame[k].nameIndex == token->nameIndex)
			{
				const InlineTag tag = InlineTagNames[static_cast<std::size_t>(token->nameIndex)].tag;
				plans[frame[k].planIndex] = RawHtmlPlan{RawHtmlRole::Open, tag};
				plans[planIndex] = RawHtmlPlan{RawHtmlRole::Close, tag};
				frame.resize(k);
				return;
			}
		}
	}
};

int plannerEnterBlockCallback(MD_BLOCKTYPE /*type*/, void* /*detail*/, void* userdata)
{
	return guarded([&] { static_cast<RawHtmlPlanner*>(userdata)->openContainer(); return 0; });
}

int plannerLeaveBlockCallback(MD_BLOCKTYPE /*type*/, void* /*detail*/, void* userdata)
{
	return guarded([&] { static_cast<RawHtmlPlanner*>(userdata)->closeContainer(); return 0; });
}

int plannerEnterSpanCallback(MD_SPANTYPE /*type*/, void* /*detail*/, void* userdata)
{
	return guarded([&] { static_cast<RawHtmlPlanner*>(userdata)->openContainer(); return 0; });
}

int plannerLeaveSpanCallback(MD_SPANTYPE /*type*/, void* /*detail*/, void* userdata)
{
	return guarded([&] { static_cast<RawHtmlPlanner*>(userdata)->closeContainer(); return 0; });
}

int plannerTextCallback(MD_TEXTTYPE type, const MD_CHAR* text, MD_SIZE size, void* userdata)
{
	return guarded([&] { static_cast<RawHtmlPlanner*>(userdata)->onText(type, text, size); return 0; });
}

std::optional<QList<RawHtmlPlan>> planRawHtml(const QByteArray& utf8, ImageReferencePool* pool)
{
	if(!utf8.contains('<'))
	{
		return QList<RawHtmlPlan>{};
	}
	RawHtmlPlanner planner;
	MD_PARSER parser{};
	parser.enter_block = &plannerEnterBlockCallback;
	parser.leave_block = &plannerLeaveBlockCallback;
	parser.enter_span = &plannerEnterSpanCallback;
	parser.leave_span = &plannerLeaveSpanCallback;
	parser.text = &plannerTextCallback;
	parser.bind_ref = [](int, const MD_ATTRIBUTE*, const MD_ATTRIBUTE*, void*) { return 0; };
	if(!parseLocal(utf8, parser, &planner, pool))
	{
		return std::nullopt;
	}
	return std::move(planner.plans);
}

constexpr qsizetype MaxEmptyImageLabel = 128;

QString emptyImageLabel(const QString& src)
{
	return src.size() <= MaxEmptyImageLabel ? src : QCoreApplication::translate("MarkdownDocument", "Image");
}

template<class TextSink, class MathSink>
void emitInlineText(QString& buffer, bool code, const ImportContext& context,
	const QList<InlineMathToken>& tokens, TextSink text, MathSink math)
{
	if(context.cjkEmphasis && !buffer.isEmpty())
	{
		buffer.remove(CjkEmphasisSentinel);
	}
	const QStringView view(buffer);
	qsizetype pos = 0;
	while(!code && context.mathPlaceholders && !tokens.isEmpty() && pos < view.size())
	{
		const qsizetype open = view.indexOf(MathPlaceholderOpen, pos);
		const qsizetype close = open < 0 ? -1 : view.indexOf(MathPlaceholderClose, open + 1);
		if(close < 0)
		{
			break;
		}
		if(open > pos)
		{
			text(view.sliced(pos, open - pos));
		}
		const auto index = decodeMathIndex(view.sliced(open + 1, close - open - 1));
		if(index && *index < tokens.size())
		{
			math(tokens.at(*index));
		}
		else
		{
			text(view.sliced(open, close - open + 1));
		}
		pos = close + 1;
	}
	if(pos < view.size())
	{
		text(view.sliced(pos));
	}
	buffer.clear();
}

// Both the document and the gallery consume the same sequence of text events.
// Entities are literal, never another opportunity to expand placeholders.
template<class State>
int inlineText(State& state, MD_TEXTTYPE type, const MD_CHAR* text, MD_SIZE size)
{
	if(type == MD_TEXT_NORMAL || type == MD_TEXT_CODE)
	{
		const bool code = type == MD_TEXT_CODE;
		if(code != state.textBufferIsCode)
		{
			state.flushTextBuffer();
		}
		state.textBufferIsCode = code;
		state.textBuffer += QString::fromUtf8(text, size);
		return 0;
	}
	state.flushTextBuffer();
	switch(type)
	{
	case MD_TEXT_ENTITY:
		state.writeText(decodeEntity(text, size));
		break;
	case MD_TEXT_BR:
		state.writeText(QString(QChar(HardLineBreakChar)));
		break;
	case MD_TEXT_SOFTBR:
		state.writeText(u" "_s);
		break;
	case MD_TEXT_NULLCHAR:
		state.writeText(QString(QChar(ReplacementChar)));
		break;
	case MD_TEXT_HTML:
	{
		if(state.nextRawHtmlPlan >= state.rawHtmlPlans.size())
		{
			return -1;
		}
		const auto plan = state.rawHtmlPlans.at(state.nextRawHtmlPlan++);
		if(plan.role == RawHtmlRole::Literal)
		{
			if(size == 1 && *text == '\n')
			{
				state.writeText(u" "_s);
			}
			else
			{
				state.textBufferIsCode = false;
				state.textBuffer = QString::fromUtf8(text, size);
			}
		}
		else if(plan.role == RawHtmlRole::LineBreak)
		{
			state.writeText(QString(QChar(HardLineBreakChar)));
		}
		else
		{
			state.formatHtml(plan);
		}
		break;
	}
	default:
		break;
	}
	return 0;
}

struct ImporterState
{
	ImporterState(
		QTextDocument* doc,
		QTextCursor cur,
		const MarkdownStyle& st,
		const ImportContext& ctx,
		const QList<InlineMathToken>& tokens,
		const QList<RawHtmlPlan>& htmlPlans)
		: document(doc)
		, cursor(std::move(cur))
		, style(st)
		, context(ctx)
		, mathTokens(tokens)
		, rawHtmlPlans(htmlPlans)
		, bindings(ctx.previewAttributes.get())
	{
		charFormatStack.push_back(QTextCharFormat{});
	}

	QTextDocument* document = nullptr;
	QTextCursor cursor;
	const MarkdownStyle& style;
	const ImportContext& context;
	const QList<InlineMathToken>& mathTokens;
	const QList<RawHtmlPlan>& rawHtmlPlans;
	qsizetype nextRawHtmlPlan = 0;
	QList<InlineMathAnchor> anchors;
	QList<QTextCharFormat> charFormatStack;
	QList<ListLevel> listStack;
	QList<ListItemState> listItemStack;
	QList<InlineImageAnchor> imageSpanStack;
	QList<InlineImageAnchor> images;
	QList<CodeAnchor> codeBlocks;
	ReferenceBindings bindings;
	QTextTable* currentTable = nullptr;
	int tableRow = -1;
	int tableCol = -1;
	int blockquoteDepth = 0;
	bool isFreshEmptyBlock = true;
	bool inExplicitLeafBlock = false;
	bool inCodeBlock = false;
	bool pendingCodeNewline = false;
	QTextBlockFormat codeBlockFormat;
	QTextCharFormat codeCharFormat;
	QString textBuffer;
	bool textBufferIsCode = false;

	qreal paragraphMargin() const
	{
		const int pt = document->defaultFont().pointSize();
		return pt > 0 ? static_cast<qreal>(pt * 2 / 3) : 0.0;
	}

	void applyContainerBlockProperties(QTextBlockFormat& blockFmt, bool applyMargins) const
	{
		if(blockquoteDepth > 0)
		{
			blockFmt.setProperty(QTextFormat::BlockQuoteLevel, blockquoteDepth);
			blockFmt.setLeftMargin(BlockQuoteIndent * static_cast<qreal>(blockquoteDepth));
		}
		if(applyMargins)
		{
			const qreal margin = paragraphMargin();
			if(margin > 0.0)
			{
				blockFmt.setTopMargin(margin);
				blockFmt.setBottomMargin(margin);
			}
		}
	}

	void pushLinkFormat(const QString& href)
	{
		QTextCharFormat fmt = charFormatStack.back();
		fmt.setAnchor(true);
		fmt.setAnchorHref(href);
		fmt.setFontUnderline(true);
		if(style.linkColor.isValid())
		{
			fmt.setForeground(style.linkColor);
		}
		charFormatStack.push_back(fmt);
	}

	QTextCharFormat codeSpanFormat() const
	{
		QTextCharFormat fmt = charFormatStack.back();
		fmt.setFontFamilies({style.monoFamily});
		fmt.setFontFixedPitch(true);
		if(style.codeBackground.isValid())
		{
			fmt.setBackground(style.codeBackground);
		}
		return fmt;
	}

	QTextCharFormat inlineTagFormat(InlineTag tag) const
	{
		QTextCharFormat fmt = charFormatStack.back();
		switch(tag)
		{
		case InlineTag::Bold:
			fmt.setFontWeight(QFont::Bold);
			break;
		case InlineTag::Italic:
			fmt.setFontItalic(true);
			break;
		case InlineTag::Underline:
			fmt.setFontUnderline(true);
			break;
		case InlineTag::Strike:
			fmt.setFontStrikeOut(true);
			break;
		case InlineTag::Superscript:
			fmt.setVerticalAlignment(QTextCharFormat::AlignSuperScript);
			break;
		case InlineTag::Subscript:
			fmt.setVerticalAlignment(QTextCharFormat::AlignSubScript);
			break;
		case InlineTag::Code:
		case InlineTag::Kbd:
			return codeSpanFormat();
		case InlineTag::Mark:
			if(style.markBackground.isValid())
			{
				fmt.setBackground(style.markBackground);
			}
			break;
		}
		return fmt;
	}

	void formatHtml(RawHtmlPlan plan)
	{
		if(plan.role == RawHtmlRole::Open)
		{
			charFormatStack.push_back(inlineTagFormat(plan.tag));
		}
		else
		{
			charFormatStack.pop_back();
		}
	}

	void writeText(const QString& text)
	{
		cursor.insertText(text, charFormatStack.back());
	}

	void clearTightParagraphFlag()
	{
		if(!listItemStack.isEmpty())
		{
			listItemStack.back().inImplicitTightPara = false;
		}
	}

	void startLeafBlock(const QTextBlockFormat& blockFmt, const QTextCharFormat& charFmt)
	{
		QTextBlockFormat effectiveFmt = blockFmt;
		bool attachToList = false;
		if(!listItemStack.isEmpty())
		{
			ListItemState& item = listItemStack.back();
			item.hasAnyChildBlock = true;
			if(!item.firstBlockUsed)
			{
				item.firstBlockUsed = true;
				attachToList = true;
				switch(item.taskMark)
				{
				case 'x':
				case 'X':
					effectiveFmt.setMarker(QTextBlockFormat::MarkerType::Checked);
					break;
				case '~':
				case '-':
					effectiveFmt.setProperty(TaskMarkProperty, static_cast<int>(item.taskMark));
					[[fallthrough]];
				case ' ':
					effectiveFmt.setMarker(QTextBlockFormat::MarkerType::Unchecked);
					break;
				default:
					break;
				}
			}
			else
			{
				effectiveFmt.setIndent(static_cast<int>(listStack.size()));
			}
		}

		if(isFreshEmptyBlock)
		{
			cursor.setBlockFormat(effectiveFmt);
			cursor.setBlockCharFormat(charFmt);
			isFreshEmptyBlock = false;
		}
		else
		{
			cursor.insertBlock(effectiveFmt, charFmt);
		}
		cursor.setCharFormat(charFmt);

		if(attachToList && !listStack.isEmpty())
		{
			ListLevel& level = listStack.back();
			if(level.list == nullptr)
			{
				level.list = cursor.createList(level.format);
			}
			else
			{
				level.list->add(cursor.block());
			}
		}
	}

	void ensureLeafBlock()
	{
		if(!inExplicitLeafBlock && !listItemStack.isEmpty() && !listItemStack.back().inImplicitTightPara)
		{
			QTextBlockFormat blockFmt;
			applyContainerBlockProperties(blockFmt, false);
			startLeafBlock(blockFmt, charFormatStack.back());
			listItemStack.back().inImplicitTightPara = true;
		}
	}

	void flushTextBuffer()
	{
		emitInlineText(textBuffer, textBufferIsCode, context, mathTokens,
			[this](QStringView text) { writeText(text.toString()); },
			[this](const InlineMathToken& token) {
				const int start = cursor.position();
				writeText(token.fallback);
				anchors.append(InlineMathAnchor{token.tex, start, cursor.position() - start});
			});
	}

	int enterBlock(MD_BLOCKTYPE type, const void* detail)
	{
		flushTextBuffer();
		switch(type)
		{
		case MD_BLOCK_DOC:
		case MD_BLOCK_THEAD:
		case MD_BLOCK_TBODY:
			break;
		case MD_BLOCK_QUOTE:
		{
			clearTightParagraphFlag();
			if(!listItemStack.isEmpty())
			{
				listItemStack.back().hasAnyChildBlock = true;
			}
			++blockquoteDepth;
			QTextCharFormat fmt = charFormatStack.back();
			if(style.quoteColor.isValid())
			{
				fmt.setForeground(style.quoteColor);
			}
			charFormatStack.push_back(fmt);
			break;
		}
		case MD_BLOCK_UL:
		{
			clearTightParagraphFlag();
			if(!listItemStack.isEmpty())
			{
				listItemStack.back().hasAnyChildBlock = true;
			}
			QTextListFormat listFmt;
			listFmt.setStyle(QTextListFormat::ListDisc);
			listFmt.setIndent(static_cast<int>(listStack.size()) + 1);
			listStack.push_back({listFmt, nullptr});
			break;
		}
		case MD_BLOCK_OL:
		{
			clearTightParagraphFlag();
			if(!listItemStack.isEmpty())
			{
				listItemStack.back().hasAnyChildBlock = true;
			}
			const auto* olDetail = static_cast<const MD_BLOCK_OL_DETAIL*>(detail);
			QTextListFormat listFmt;
			listFmt.setStyle(QTextListFormat::ListDecimal);
			listFmt.setStart(static_cast<int>(olDetail->start));
			listFmt.setIndent(static_cast<int>(listStack.size()) + 1);
			listStack.push_back({listFmt, nullptr});
			break;
		}
		case MD_BLOCK_LI:
		{
			const auto* liDetail = static_cast<const MD_BLOCK_LI_DETAIL*>(detail);
			ListItemState item;
			if(liDetail->is_task)
			{
				item.taskMark = liDetail->task_mark;
			}
			listItemStack.push_back(item);
			break;
		}
		case MD_BLOCK_HR:
		{
			clearTightParagraphFlag();
			QTextBlockFormat blockFmt;
			applyContainerBlockProperties(blockFmt, false);
			blockFmt.setProperty(QTextFormat::BlockTrailingHorizontalRulerWidth,
			                     QTextLength(QTextLength::PercentageLength, 100.0));
			startLeafBlock(blockFmt, charFormatStack.back());
			break;
		}
		case MD_BLOCK_H:
		{
			clearTightParagraphFlag();
			const auto* hDetail = static_cast<const MD_BLOCK_H_DETAIL*>(detail);
			const int level = static_cast<int>(hDetail->level);
			QTextBlockFormat blockFmt;
			blockFmt.setHeadingLevel(level);
			applyContainerBlockProperties(blockFmt, true);
			QTextCharFormat charFmt = charFormatStack.back();
			charFmt.setFontWeight(QFont::Bold);
			charFmt.setProperty(QTextFormat::FontSizeAdjustment, 4 - level);
			charFormatStack.push_back(charFmt);
			inExplicitLeafBlock = true;
			startLeafBlock(blockFmt, charFmt);
			break;
		}
		case MD_BLOCK_CODE:
		{
			clearTightParagraphFlag();
			inCodeBlock = true;
			pendingCodeNewline = false;
			codeBlockFormat = QTextBlockFormat{};
			applyContainerBlockProperties(codeBlockFormat, false);
			if(style.embedCodeBlocks)
			{
				codeBlockFormat.setLayoutDirection(Qt::LeftToRight);
				codeBlockFormat.setAlignment(Qt::AlignLeft | Qt::AlignAbsolute);
			}
			codeCharFormat = charFormatStack.back();
			codeCharFormat.setFontFamilies({style.monoFamily});
			codeCharFormat.setFontFixedPitch(true);
			if(style.codeBackground.isValid())
			{
				codeBlockFormat.setBackground(style.codeBackground);
				codeCharFormat.setBackground(style.codeBackground);
			}
			inExplicitLeafBlock = true;
			startLeafBlock(codeBlockFormat, codeCharFormat);
			if(style.embedCodeBlocks)
			{
				codeBlocks.append(CodeAnchor{cursor.position(), {}});
				cursor.insertText(u"\u200B"_s, codeCharFormat);
			}
			else if(!listStack.isEmpty())
			{
				codeBlockFormat.setIndent(static_cast<int>(listStack.size()));
			}
			break;
		}
		case MD_BLOCK_P:
		{
			clearTightParagraphFlag();
			QTextBlockFormat blockFmt;
			applyContainerBlockProperties(blockFmt, true);
			inExplicitLeafBlock = true;
			startLeafBlock(blockFmt, charFormatStack.back());
			break;
		}
		case MD_BLOCK_TABLE:
		{
			clearTightParagraphFlag();
			if(!listItemStack.isEmpty())
			{
				listItemStack.back().hasAnyChildBlock = true;
				listItemStack.back().firstBlockUsed = true;
			}
			if(!isFreshEmptyBlock)
			{
				cursor.insertBlock(QTextBlockFormat{}, QTextCharFormat{});
			}
			QTextTableFormat tableFmt;
			tableFmt.setBorder(TableBorderWidth);
			tableFmt.setBorderStyle(QTextFrameFormat::BorderStyle_Solid);
			tableFmt.setCellPadding(TableCellPadding);
			currentTable = cursor.insertTable(1, 1, tableFmt);
			tableRow = -1;
			tableCol = -1;
			isFreshEmptyBlock = false;
			break;
		}
		case MD_BLOCK_TR:
		{
			++tableRow;
			tableCol = -1;
			if(tableRow >= currentTable->rows())
			{
				currentTable->appendRows(1);
			}
			break;
		}
		case MD_BLOCK_TH:
		case MD_BLOCK_TD:
		{
			++tableCol;
			if(tableCol >= currentTable->columns())
			{
				currentTable->appendColumns(1);
			}
			cursor = currentTable->cellAt(tableRow, tableCol).firstCursorPosition();
			const auto* tdDetail = static_cast<const MD_BLOCK_TD_DETAIL*>(detail);
			const Qt::Alignment align = alignmentFor(tdDetail->align);
			if(align != Qt::Alignment{})
			{
				QTextBlockFormat cellBlockFmt;
				cellBlockFmt.setAlignment(align);
				cursor.setBlockFormat(cellBlockFmt);
			}
			QTextCharFormat cellCharFmt = charFormatStack.back();
			if(type == MD_BLOCK_TH)
			{
				cellCharFmt.setFontWeight(QFont::Bold);
			}
			charFormatStack.push_back(cellCharFmt);
			cursor.setCharFormat(cellCharFmt);
			inExplicitLeafBlock = true;
			break;
		}
		default:
			break;
		}
		return 0;
	}

	int leaveBlock(MD_BLOCKTYPE type)
	{
		flushTextBuffer();
		switch(type)
		{
		case MD_BLOCK_DOC:
		case MD_BLOCK_HR:
		case MD_BLOCK_THEAD:
		case MD_BLOCK_TBODY:
		case MD_BLOCK_TR:
			break;
		case MD_BLOCK_QUOTE:
			charFormatStack.pop_back();
			--blockquoteDepth;
			break;
		case MD_BLOCK_UL:
		case MD_BLOCK_OL:
			listStack.pop_back();
			break;
		case MD_BLOCK_LI:
			if(!listItemStack.back().hasAnyChildBlock)
			{
				QTextBlockFormat blockFmt;
				applyContainerBlockProperties(blockFmt, false);
				startLeafBlock(blockFmt, charFormatStack.back());
			}
			listItemStack.pop_back();
			break;
		case MD_BLOCK_H:
			charFormatStack.pop_back();
			inExplicitLeafBlock = false;
			break;
		case MD_BLOCK_CODE:
			inCodeBlock = false;
			pendingCodeNewline = false;
			inExplicitLeafBlock = false;
			break;
		case MD_BLOCK_P:
			inExplicitLeafBlock = false;
			break;
		case MD_BLOCK_TABLE:
			currentTable = nullptr;
			tableRow = -1;
			tableCol = -1;
			cursor.movePosition(QTextCursor::End);
			isFreshEmptyBlock = true;
			break;
		case MD_BLOCK_TH:
		case MD_BLOCK_TD:
			charFormatStack.pop_back();
			inExplicitLeafBlock = false;
			break;
		default:
			break;
		}
		return 0;
	}

	int enterSpan(MD_SPANTYPE type, const void* detail)
	{
		flushTextBuffer();
		ensureLeafBlock();
		switch(type)
		{
		case MD_SPAN_EM:
		{
			QTextCharFormat fmt = charFormatStack.back();
			fmt.setFontItalic(true);
			charFormatStack.push_back(fmt);
			break;
		}
		case MD_SPAN_STRONG:
		{
			QTextCharFormat fmt = charFormatStack.back();
			fmt.setFontWeight(QFont::Bold);
			charFormatStack.push_back(fmt);
			break;
		}
		case MD_SPAN_DEL:
		{
			QTextCharFormat fmt = charFormatStack.back();
			fmt.setFontStrikeOut(true);
			charFormatStack.push_back(fmt);
			break;
		}
		case MD_SPAN_A:
		{
			const auto href = bindings.href(*static_cast<const MD_SPAN_A_DETAIL*>(detail));
			if(!href)
			{
				return -1;
			}
			pushLinkFormat(*href);
			break;
		}
		case MD_SPAN_IMG:
		{
			const auto* imgDetail = static_cast<const MD_SPAN_IMG_DETAIL*>(detail);
			InlineImageAnchor img;
			if(imageSpanStack.isEmpty())
			{
				if(!bindings.image(*imgDetail, img))
				{
					return -1;
				}
			}
			else if(imgDetail->ref_slot && !bindings.lookup(imgDetail->ref_slot))
			{
				return -1;
			}
			if(!img.src.isEmpty())
			{
				img.start = cursor.position();
				img.outerHref = charFormatStack.back().anchorHref();
				pushLinkFormat(img.src);
			}
			else
			{
				charFormatStack.push_back(QTextCharFormat(charFormatStack.back()));
			}
			imageSpanStack.append(std::move(img));
			break;
		}
		case MD_SPAN_CODE:
			charFormatStack.push_back(codeSpanFormat());
			break;
		default:
			break;
		}
		return 0;
	}

	int leaveSpan(MD_SPANTYPE type)
	{
		flushTextBuffer();
		switch(type)
		{
		case MD_SPAN_EM:
		case MD_SPAN_STRONG:
		case MD_SPAN_DEL:
		case MD_SPAN_A:
		case MD_SPAN_CODE:
			charFormatStack.pop_back();
			break;
		case MD_SPAN_IMG:
		{
			if(imageSpanStack.isEmpty())
			{
				return -1;
			}
			InlineImageAnchor img = imageSpanStack.takeLast();
			if(imageSpanStack.isEmpty() && !img.src.isEmpty())
			{
				if(cursor.position() == img.start)
				{
					writeText(context.previewAttributes ? u"\uFFFC"_s : emptyImageLabel(img.src));
				}
				else
				{
					QTextCursor selection(cursor);
					selection.setPosition(img.start, QTextCursor::KeepAnchor);
					img.alt = selection.selectedText();
				}
				img.length = cursor.position() - img.start;
				images.append(std::move(img));
			}
			charFormatStack.pop_back();
			break;
		}
		default:
			break;
		}
		return 0;
	}

	int onText(MD_TEXTTYPE type, const MD_CHAR* text, MD_SIZE size)
	{
		if(size == 0)
		{
			return 0;
		}
		if(inCodeBlock)
		{
			// MD4C terminates every line, even an unterminated last line. Emit a
			// break only once the following line has actually begun.
			if(pendingCodeNewline)
			{
				if(style.embedCodeBlocks)
				{
					codeBlocks.last().text += u'\n';
				}
				else
				{
					cursor.insertBlock(codeBlockFormat, codeCharFormat);
					cursor.setCharFormat(codeCharFormat);
				}
			}
			pendingCodeNewline = size == 1 && text[0] == '\n';
			if(pendingCodeNewline)
			{
				return 0;
			}
			QString chunk = type == MD_TEXT_NULLCHAR ? QString(QChar(ReplacementChar)) : QString::fromUtf8(text, size);
			if(context.cjkEmphasis)
			{
				chunk.remove(CjkEmphasisSentinel);
			}
			if(style.embedCodeBlocks)
			{
				codeBlocks.last().text += chunk;
			}
			else
			{
				cursor.insertText(chunk, codeCharFormat);
			}
			return 0;
		}

		ensureLeafBlock();
		return inlineText(*this, type, text, size);
	}
};

int enterBlockCallback(MD_BLOCKTYPE type, void* detail, void* userdata)
{
	return guarded([&] { return static_cast<ImporterState*>(userdata)->enterBlock(type, detail); });
}

int leaveBlockCallback(MD_BLOCKTYPE type, void* /*detail*/, void* userdata)
{
	return guarded([&] { return static_cast<ImporterState*>(userdata)->leaveBlock(type); });
}

int enterSpanCallback(MD_SPANTYPE type, void* detail, void* userdata)
{
	return guarded([&] { return static_cast<ImporterState*>(userdata)->enterSpan(type, detail); });
}

int leaveSpanCallback(MD_SPANTYPE type, void* /*detail*/, void* userdata)
{
	return guarded([&] { return static_cast<ImporterState*>(userdata)->leaveSpan(type); });
}

int textCallback(MD_TEXTTYPE type, const MD_CHAR* text, MD_SIZE size, void* userdata)
{
	return guarded([&] { return static_cast<ImporterState*>(userdata)->onText(type, text, size); });
}

ImportResult runImport(
	QTextDocument* document,
	QTextCursor& cursor,
	QStringView markdown,
	const MarkdownStyle& style,
	const ImportContext& requested)
{
	const int start = cursor.position();
	const auto fallback = [&]() -> ImportResult {
		cursor.setPosition(start);
		cursor.movePosition(QTextCursor::End, QTextCursor::KeepAnchor);
		cursor.removeSelectedText();
		cursor.setBlockFormat(QTextBlockFormat{});
		cursor.setBlockCharFormat(QTextCharFormat{});
		cursor.insertText(markdown.toString(), QTextCharFormat{});
		return {{}, document->lastBlock().blockNumber() + (markdown.isEmpty() ? 0 : 1), {}};
	};
	auto* pool = requested.previewAttributes.get();
	if(pool && !pool->ensureReady())
	{
		return fallback();
	}
	const auto context = pool ? previewContextFor(markdown, requested.previewAttributes) : requested;
	const PreparedMarkdown prepared = prepareMarkdown(markdown, context.cjkEmphasis, context.mathPlaceholders);
	const QByteArray utf8 = prepared.text.toUtf8();
	const auto plans = planRawHtml(utf8, pool);
	if(!plans)
	{
		return fallback();
	}
	ImporterState state(document, cursor, style, context, prepared.inlineMath, *plans);

	if(!prepared.text.isEmpty())
	{
		MD_PARSER parser{};
		parser.bind_ref = &bindReference<ImporterState>;
		parser.enter_block = &enterBlockCallback;
		parser.leave_block = &leaveBlockCallback;
		parser.enter_span = &enterSpanCallback;
		parser.leave_span = &leaveSpanCallback;
		parser.text = &textCallback;
		if(!parseLocal(utf8, parser, &state, pool) || !state.imageSpanStack.isEmpty() || state.nextRawHtmlPlan != plans->size())
		{
			return fallback();
		}
		state.flushTextBuffer();
	}

	const int nextBlockNumber = state.isFreshEmptyBlock
	                              ? state.cursor.block().blockNumber()
	                              : document->lastBlock().blockNumber() + 1;
	return {std::move(state.anchors), nextBlockNumber, std::move(state.images), std::move(state.codeBlocks)};
}

// The gallery needs occurrences even for rows which have never had a QML delegate.
struct Index
{
	ReferenceBindings bindings;
	const ImportContext& context;
	const QList<InlineMathToken>& mathTokens;
	const QList<RawHtmlPlan>& rawHtmlPlans;
	qsizetype nextRawHtmlPlan = 0;
	QList<InlineImageAnchor> images{};
	QList<QString> links{};
	InlineImageAnchor current{};
	int depth = 0;
	QString textBuffer{};
	bool textBufferIsCode = false;

	void writeText(QStringView text)
	{
		// Match one QTextCursor::insertText call: newlines and Qt frame markers start
		// blocks, which selectedText() joins with paragraph separators.
		qsizetype start = 0;
		for(qsizetype i = 0; i < text.size(); ++i)
		{
			const QChar ch = text.at(i);
			if(ch != u'\r' && ch != u'\n' && ch != u'\uFDD0' && ch != u'\uFDD1')
			{
				continue;
			}
			current.alt += text.sliced(start, i - start);
			current.alt += u'\u2029';
			if(ch == u'\r' && i + 1 < text.size() && text.at(i + 1) == u'\n')
			{
				++i;
			}
			start = i + 1;
		}
		current.alt += text.sliced(start);
	}

	void formatHtml(RawHtmlPlan) {}

	void flushTextBuffer()
	{
		emitInlineText(textBuffer, textBufferIsCode, context, mathTokens,
			[this](QStringView text) { writeText(text); },
			[this](const InlineMathToken& token) { writeText(token.fallback); });
	}

	int enter(MD_SPANTYPE type, void* detail)
	{
		flushTextBuffer();
		if(type == MD_SPAN_A)
		{
			const auto href = bindings.href(*static_cast<const MD_SPAN_A_DETAIL*>(detail));
			if(!href)
			{
				return -1;
			}
			links.append(*href);
		}
		if(type == MD_SPAN_IMG)
		{
			const auto& image = *static_cast<MD_SPAN_IMG_DETAIL*>(detail);
			if(depth++ == 0)
			{
				if(!links.isEmpty())
				{
					current.outerHref = links.constLast();
				}
				return bindings.image(image, current) ? 0 : -1;
			}
			if(image.ref_slot && !bindings.lookup(image.ref_slot))
			{
				return -1;
			}
		}
		return 0;
	}

	int leave(MD_SPANTYPE type)
	{
		flushTextBuffer();
		if(type == MD_SPAN_A)
		{
			if(links.isEmpty())
			{
				return -1;
			}
			links.removeLast();
		}
		if(type == MD_SPAN_IMG && --depth == 0)
		{
			if(!current.src.isEmpty())
			{
				images.append(std::move(current));
			}
			current = {};
		}
		return depth < 0 ? -1 : 0;
	}

	int onText(MD_TEXTTYPE type, const MD_CHAR* text, MD_SIZE size)
	{
		if(size == 0)
		{
			return 0;
		}
		if(depth == 0)
		{
			if(type == MD_TEXT_HTML && ++nextRawHtmlPlan > rawHtmlPlans.size())
			{
				return -1;
			}
			return 0;
		}
		return inlineText(*this, type, text, size);
	}
};

} // namespace

QList<InlineImageAnchor> imageIndex(const QString& text, const ImageReferences& references)
{
	auto* pool = references.pool.get();
	++pool->stats.indexCalls;
	if(!pool->ensureReady())
	{
		return {};
	}
	const auto context = previewContextFor(text, references.pool);
	const auto prepared = prepareMarkdown(text, context.cjkEmphasis, context.mathPlaceholders);
	const QByteArray utf8 = prepared.text.toUtf8();
	const auto plans = planRawHtml(utf8, pool);
	if(!plans)
	{
		return {};
	}
	Index state{ReferenceBindings(pool), context, prepared.inlineMath, *plans};
	MD_PARSER parser{};
	parser.bind_ref = &bindReference<Index>;
	parser.enter_block = parser.leave_block = [](MD_BLOCKTYPE, void*, void*) { return 0; };
	parser.enter_span = [](MD_SPANTYPE type, void* detail, void* data) {
		return guarded([&] { return static_cast<Index*>(data)->enter(type, detail); });
	};
	parser.leave_span = [](MD_SPANTYPE type, void*, void* data) {
		return guarded([&] { return static_cast<Index*>(data)->leave(type); });
	};
	parser.text = [](MD_TEXTTYPE type, const MD_CHAR* chars, MD_SIZE size, void* data) {
		return guarded([&] { return static_cast<Index*>(data)->onText(type, chars, size); });
	};
	if(!parseLocal(utf8, parser, &state, pool) || state.depth != 0 || !state.links.isEmpty() || state.nextRawHtmlPlan != plans->size())
	{
		return {};
	}
	return std::move(state.images);
}

ImportContext importContextFor(QStringView wholeSource)
{
	return {
		!wholeSource.contains(CjkEmphasisSentinel),
		!wholeSource.contains(MathPlaceholderOpen) && !wholeSource.contains(MathPlaceholderClose),
	};
}

ImportResult importMarkdown(
	QTextDocument* document,
	QStringView markdown,
	const MarkdownStyle& style,
	const ImportContext& context)
{
	Q_ASSERT(document != nullptr);
	document->clear();
	QTextCursor cursor(document);
	cursor.beginEditBlock();
	const ImportResult result = runImport(document, cursor, markdown, style, context);
	cursor.endEditBlock();
	return result;
}

ImportResult appendMarkdown(
	QTextDocument* document,
	int fromBlockNumber,
	QStringView markdown,
	const MarkdownStyle& style,
	const ImportContext& context)
{
	Q_ASSERT(document != nullptr);
	Q_ASSERT(fromBlockNumber >= 0 && fromBlockNumber <= document->blockCount());

	QTextCursor cursor(document);
	cursor.beginEditBlock();
	if(fromBlockNumber == document->blockCount())
	{
		cursor.movePosition(QTextCursor::End);
		cursor.insertBlock(QTextBlockFormat{}, QTextCharFormat{});
	}
	else
	{
		const QTextBlock block = document->findBlockByNumber(fromBlockNumber);
		cursor.setPosition(block.position());
		const int endPos = document->characterCount() - 1;
		if(endPos > block.position())
		{
			cursor.setPosition(endPos, QTextCursor::KeepAnchor);
			cursor.removeSelectedText();
		}
		cursor.setBlockFormat(QTextBlockFormat{});
		cursor.setBlockCharFormat(QTextCharFormat{});
	}

	const ImportResult result = runImport(document, cursor, markdown, style, context);
	// A tail like ">" has no leaf yet. Undo the extra paragraph, not a table's frame end.
	if(result.nextBlockNumber == fromBlockNumber && fromBlockNumber > 0
	   && document->characterAt(cursor.position() - 1) == QChar::ParagraphSeparator)
	{
		cursor.deletePreviousChar();
	}
	cursor.endEditBlock();
	return result;
}

} // namespace refgui::session
