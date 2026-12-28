#include "session/markdown_importer.h"

#include <QByteArray>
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
	bool isTask = false;
	bool taskChecked = false;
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
	static_cast<RawHtmlPlanner*>(userdata)->openContainer();
	return 0;
}

int plannerLeaveBlockCallback(MD_BLOCKTYPE /*type*/, void* /*detail*/, void* userdata)
{
	static_cast<RawHtmlPlanner*>(userdata)->closeContainer();
	return 0;
}

int plannerEnterSpanCallback(MD_SPANTYPE /*type*/, void* /*detail*/, void* userdata)
{
	static_cast<RawHtmlPlanner*>(userdata)->openContainer();
	return 0;
}

int plannerLeaveSpanCallback(MD_SPANTYPE /*type*/, void* /*detail*/, void* userdata)
{
	static_cast<RawHtmlPlanner*>(userdata)->closeContainer();
	return 0;
}

int plannerTextCallback(MD_TEXTTYPE type, const MD_CHAR* text, MD_SIZE size, void* userdata)
{
	static_cast<RawHtmlPlanner*>(userdata)->onText(type, text, size);
	return 0;
}

QList<RawHtmlPlan> planRawHtml(const QByteArray& utf8)
{
	RawHtmlPlanner planner;
	MD_PARSER parser{};
	parser.abi_version = 0;
	parser.flags = ParserFlags;
	parser.enter_block = &plannerEnterBlockCallback;
	parser.leave_block = &plannerLeaveBlockCallback;
	parser.enter_span = &plannerEnterSpanCallback;
	parser.leave_span = &plannerLeaveSpanCallback;
	parser.text = &plannerTextCallback;
	const int rc = md_parse(utf8.constData(), static_cast<MD_SIZE>(utf8.size()), &parser, &planner);
	if(rc != 0)
		qFatal("md_parse failed: %d", rc);
	return planner.plans;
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
	QSet<QString> imageAttributes;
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

	void onRawHtml(const QString& chunk)
	{
		const RawHtmlPlan plan = rawHtmlPlans.at(nextRawHtmlPlan++);
		switch(plan.role)
		{
		case RawHtmlRole::Literal:
			if(chunk == u"\n")
			{
				flushTextBuffer();
				cursor.insertText(u" "_s, charFormatStack.back());
				return;
			}
			if(textBufferIsCode && !textBuffer.isEmpty())
			{
				flushTextBuffer();
			}
			textBufferIsCode = false;
			textBuffer += chunk;
			break;
		case RawHtmlRole::LineBreak:
			flushTextBuffer();
			cursor.insertText(QString(QChar(HardLineBreakChar)), charFormatStack.back());
			break;
		case RawHtmlRole::Open:
			flushTextBuffer();
			charFormatStack.push_back(inlineTagFormat(plan.tag));
			break;
		case RawHtmlRole::Close:
			flushTextBuffer();
			charFormatStack.pop_back();
			break;
		}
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
				if(item.isTask)
				{
					effectiveFmt.setMarker(item.taskChecked
					                           ? QTextBlockFormat::MarkerType::Checked
					                           : QTextBlockFormat::MarkerType::Unchecked);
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
		if(textBuffer.isEmpty())
		{
			return;
		}
		if(context.cjkEmphasis)
		{
			textBuffer.remove(CjkEmphasisSentinel);
		}
		if(textBuffer.isEmpty())
		{
			return;
		}
		if(textBufferIsCode || !context.mathPlaceholders || mathTokens.isEmpty())
		{
			cursor.insertText(textBuffer, charFormatStack.back());
			textBuffer.clear();
			return;
		}

		qsizetype pos = 0;
		while(pos < textBuffer.size())
		{
			const qsizetype openPos = textBuffer.indexOf(MathPlaceholderOpen, pos);
			if(openPos < 0)
			{
				cursor.insertText(textBuffer.sliced(pos), charFormatStack.back());
				break;
			}
			if(openPos > pos)
			{
				cursor.insertText(textBuffer.sliced(pos, openPos - pos), charFormatStack.back());
			}
			const qsizetype closePos = textBuffer.indexOf(MathPlaceholderClose, openPos + 1);
			if(closePos < 0)
			{
				cursor.insertText(textBuffer.sliced(openPos), charFormatStack.back());
				break;
			}
			const std::optional<qsizetype> tokenIdx = decodeMathIndex(
				QStringView(textBuffer).sliced(openPos + 1, closePos - openPos - 1));
			if(tokenIdx && *tokenIdx >= 0 && *tokenIdx < mathTokens.size())
			{
				const InlineMathToken& token = mathTokens.at(*tokenIdx);
				const int start = cursor.position();
				cursor.insertText(token.fallback, charFormatStack.back());
				const int length = cursor.position() - start;
				anchors.append(InlineMathAnchor{token.tex, start, length});
			}
			else
			{
				cursor.insertText(textBuffer.sliced(openPos, closePos - openPos + 1), charFormatStack.back());
			}
			pos = closePos + 1;
		}
		textBuffer.clear();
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
			item.isTask = (liDetail->is_task != 0);
			item.taskChecked = item.isTask && (liDetail->task_mark != ' ');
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
			if(!listStack.isEmpty())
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

	// Share repeated attributes across all cells of this part.
	QString imageAttribute(const MD_ATTRIBUTE& attribute)
	{
		auto& pool = context.previewAttributes ? *context.previewAttributes : imageAttributes;
		return *pool.insert(resolveAttribute(attribute));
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
			const auto* aDetail = static_cast<const MD_SPAN_A_DETAIL*>(detail);
			pushLinkFormat(imageAttribute(aDetail->href));
			break;
		}
		case MD_SPAN_IMG:
		{
			const auto* imgDetail = static_cast<const MD_SPAN_IMG_DETAIL*>(detail);
			const QString src = imageAttribute(imgDetail->src);
			imageSpanStack.append(InlineImageAnchor{src, {}, imageAttribute(imgDetail->title),
			                                         charFormatStack.back().anchorHref(), cursor.position()});
			pushLinkFormat(src);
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
			InlineImageAnchor img = imageSpanStack.takeLast();
			if(cursor.position() == img.start)
			{
				cursor.insertText(context.previewAttributes ? u"\uFFFC"_s : img.src, charFormatStack.back());
			}
			else
			{
				QTextCursor selection(cursor);
				selection.setPosition(img.start, QTextCursor::KeepAnchor);
				img.alt = selection.selectedText();
			}
			if(imageSpanStack.isEmpty() && !img.src.isEmpty())
			{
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
			if(size == 1 && text[0] == '\n')
			{
				if(pendingCodeNewline)
				{
					cursor.insertBlock(codeBlockFormat, codeCharFormat);
					cursor.setCharFormat(codeCharFormat);
				}
				pendingCodeNewline = true;
				return 0;
			}
			if(pendingCodeNewline)
			{
				cursor.insertBlock(codeBlockFormat, codeCharFormat);
				cursor.setCharFormat(codeCharFormat);
				pendingCodeNewline = false;
			}
			if(type == MD_TEXT_NULLCHAR)
			{
				cursor.insertText(QString(QChar(ReplacementChar)), codeCharFormat);
			}
			else
			{
				QString chunk = QString::fromUtf8(text, static_cast<qsizetype>(size));
				if(context.cjkEmphasis)
				{
					chunk.remove(CjkEmphasisSentinel);
				}
				cursor.insertText(chunk, codeCharFormat);
			}
			return 0;
		}

		ensureLeafBlock();
		switch(type)
		{
		case MD_TEXT_NORMAL:
			if(textBufferIsCode && !textBuffer.isEmpty())
			{
				flushTextBuffer();
			}
			textBufferIsCode = false;
			textBuffer += QString::fromUtf8(text, static_cast<qsizetype>(size));
			break;
		case MD_TEXT_CODE:
			if(!textBufferIsCode && !textBuffer.isEmpty())
			{
				flushTextBuffer();
			}
			textBufferIsCode = true;
			textBuffer += QString::fromUtf8(text, static_cast<qsizetype>(size));
			break;
		case MD_TEXT_ENTITY:
			flushTextBuffer();
			cursor.insertText(decodeEntity(text, size), charFormatStack.back());
			break;
		case MD_TEXT_BR:
			flushTextBuffer();
			cursor.insertText(QString(QChar(HardLineBreakChar)), charFormatStack.back());
			break;
		case MD_TEXT_SOFTBR:
			flushTextBuffer();
			cursor.insertText(u" "_s, charFormatStack.back());
			break;
		case MD_TEXT_NULLCHAR:
			flushTextBuffer();
			cursor.insertText(QString(QChar(ReplacementChar)), charFormatStack.back());
			break;
		case MD_TEXT_HTML:
			onRawHtml(QString::fromUtf8(text, static_cast<qsizetype>(size)));
			break;
		default:
			break;
		}
		return 0;
	}
};

int enterBlockCallback(MD_BLOCKTYPE type, void* detail, void* userdata)
{
	return static_cast<ImporterState*>(userdata)->enterBlock(type, detail);
}

int leaveBlockCallback(MD_BLOCKTYPE type, void* /*detail*/, void* userdata)
{
	return static_cast<ImporterState*>(userdata)->leaveBlock(type);
}

int enterSpanCallback(MD_SPANTYPE type, void* detail, void* userdata)
{
	return static_cast<ImporterState*>(userdata)->enterSpan(type, detail);
}

int leaveSpanCallback(MD_SPANTYPE type, void* /*detail*/, void* userdata)
{
	return static_cast<ImporterState*>(userdata)->leaveSpan(type);
}

int textCallback(MD_TEXTTYPE type, const MD_CHAR* text, MD_SIZE size, void* userdata)
{
	return static_cast<ImporterState*>(userdata)->onText(type, text, size);
}

ImportResult runImport(
	QTextDocument* document,
	QTextCursor& cursor,
	QStringView markdown,
	const MarkdownStyle& style,
	const ImportContext& context)
{
	const PreparedMarkdown prepared = prepareMarkdown(markdown, context.cjkEmphasis, context.mathPlaceholders);
	const QByteArray utf8 = prepared.text.toUtf8();
	const QList<RawHtmlPlan> rawHtmlPlans = utf8.contains('<') ? planRawHtml(utf8) : QList<RawHtmlPlan>{};
	ImporterState state(document, cursor, style, context, prepared.inlineMath, rawHtmlPlans);

	if(!prepared.text.isEmpty())
	{
		MD_PARSER parser{};
		parser.abi_version = 0;
		parser.flags = ParserFlags;
		parser.enter_block = &enterBlockCallback;
		parser.leave_block = &leaveBlockCallback;
		parser.enter_span = &enterSpanCallback;
		parser.leave_span = &leaveSpanCallback;
		parser.text = &textCallback;
		const int rc = md_parse(utf8.constData(), static_cast<MD_SIZE>(utf8.size()), &parser, &state);
		if(rc != 0)
			qFatal("md_parse failed: %d", rc);
		state.flushTextBuffer();
	}

	const int nextBlockNumber = state.isFreshEmptyBlock
	                              ? state.cursor.block().blockNumber()
	                              : document->lastBlock().blockNumber() + 1;
	return {std::move(state.anchors), nextBlockNumber, std::move(state.images)};
}

} // namespace

QString imageReferenceDefinitions(QStringView part)
{
	if(!part.contains(u"]:"))
	{
		return {};
	}
	QString definitions;
	MD_PARSER parser{};
	parser.flags = ParserFlags & ~static_cast<unsigned>(MD_FLAG_NOHTMLBLOCKS);
	parser.enter_block = parser.leave_block = [](MD_BLOCKTYPE, void*, void*) { return 0; };
	parser.enter_span = parser.leave_span = [](MD_SPANTYPE, void*, void*) { return 0; };
	parser.text = [](MD_TEXTTYPE, const MD_CHAR*, MD_SIZE, void*) { return 0; };
	parser.ref_definition_line = [](const MD_CHAR* line, MD_SIZE size, void* data) {
		*static_cast<QString*>(data) += QString::fromUtf8(line, size) + u'\n';
	};
	const QByteArray utf8 = part.toUtf8();
	const int rc = md_parse(utf8.constData(), static_cast<MD_SIZE>(utf8.size()), &parser, &definitions);
	if(rc != 0)
	{
		qFatal("md_parse failed: %d", rc);
	}
	return definitions;
}

// The gallery needs occurrences even for rows which have never had a QML delegate.
QList<InlineImageAnchor> imageIndex(const QString& text, const ImageReferences& references)
{
	const QString source = references.source(text);
	const ImportContext context = importContextFor(source);
	const PreparedMarkdown prepared = prepareMarkdown(source, context.cjkEmphasis, context.mathPlaceholders);
	const QByteArray utf8 = prepared.text.toUtf8();
	struct Index
	{
		QSet<QString>& pool;
		QList<InlineImageAnchor> images{};
		int depth = 0;
		bool cjk;
	};
	Index state{*references.pool, {}, 0, context.cjkEmphasis};
	MD_PARSER parser{};
	parser.flags = ParserFlags;
	parser.enter_block = parser.leave_block = [](MD_BLOCKTYPE, void*, void*) { return 0; };
	parser.enter_span = [](MD_SPANTYPE type, void* detail, void* data) {
		auto& index = *static_cast<Index*>(data);
		if(type == MD_SPAN_IMG && ++index.depth == 1)
		{
			const auto& attr = static_cast<MD_SPAN_IMG_DETAIL*>(detail)->src;
			InlineImageAnchor image;
			image.src = *index.pool.insert(resolveAttribute(attr));
			index.images.append(std::move(image));
		}
		return 0;
	};
	parser.leave_span = [](MD_SPANTYPE type, void*, void* data) {
		auto& index = *static_cast<Index*>(data);
		if(type == MD_SPAN_IMG && --index.depth == 0 && index.images.last().src.isEmpty())
		{
			index.images.removeLast();
		}
		return 0;
	};
	parser.text = [](MD_TEXTTYPE type, const MD_CHAR* chars, MD_SIZE length, void* data) {
		auto& index = *static_cast<Index*>(data);
		if(index.depth > 0)
		{
			QString chunk = type == MD_TEXT_ENTITY ? decodeEntity(chars, length) : QString::fromUtf8(chars, length);
			if(index.cjk)
			{
				chunk.remove(CjkEmphasisSentinel);
			}
			index.images.last().alt += chunk;
		}
		return 0;
	};
	const int rc = md_parse(utf8.constData(), static_cast<MD_SIZE>(utf8.size()), &parser, &state);
	if(rc != 0)
	{
		qFatal("md_parse failed: %d", rc);
	}
	return state.images;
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
	cursor.endEditBlock();
	return result;
}

} // namespace refgui::session
