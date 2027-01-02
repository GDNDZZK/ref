#include "session/blocks.h"
#include "session/markdown_importer.h"

#include <QCryptographicHash>
#include <QJsonArray>
#include <QJsonDocument>
#include <QVariantMap>

#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::session
{
namespace
{

// Same word as the server uses for a turn the user cancelled; such a turn is not an error to show.
constexpr QLatin1StringView AbortedError = "aborted"_L1;
// Where the server puts the tail of the output of a running tool in the tool's meta.
constexpr qsizetype NotAPart = -1; // partIndex of a block that belongs to the message, not to a part
constexpr QLatin1StringView LiveOutputKey = "live_output"_L1;

// A block with the identity fields filled in.
Block makeBlock(Block::Kind kind, const MessageHeader& header, qsizetype partIndex)
{
	const bool fromUser = header.role == proto::Role::User;
	const bool isPeer = header.source.kind == proto::MessageSource::Kind::Peer;
	const bool namesSender = isPeer || header.source.kind == proto::MessageSource::Kind::Spawn;
	const bool isInstructions = header.source.kind == proto::MessageSource::Kind::Instructions;
	return {
		.kind = kind,
		.messageId = header.id,
		.partIndex = partIndex,
		.sourceKind = fromUser ? std::optional(header.source.kind) : std::nullopt,
		.sender = namesSender ? header.source.fromName : QString(),
		.senderId = namesSender ? header.source.fromId : QString(),
		.peerMessageId = isPeer ? header.source.msgId : QString(),
		.instructionPaths = isInstructions ? header.source.paths : QStringList(),
		.time = header.time,
	};
}

void startBlock(QList<Block>& blocks, Block block)
{
	if(!blocks.isEmpty())
	{
		blocks.last().streaming = false; // only the newest block receives content
	}
	block.streaming = true;
	blocks.append(std::move(block));
}

void applyTableEvent(QList<Block>& blocks, const TableSplitter::Event& event, const Block& identity)
{
	if(const auto* started = std::get_if<TableSplitter::TableStarted>(&event))
	{
		if(started->replaceChars > 0 && !blocks.isEmpty() && blocks.last().kind == Block::Kind::Markdown)
		{
			QString& content = blocks.last().content;
			content.chop(std::min(started->replaceChars, content.size()));
			while(content.endsWith(u'\n'))
			{
				content.chop(1);
			}
			if(content.isEmpty())
			{
				blocks.removeLast();
			}
		}
		Block table = identity;
		table.kind = Block::Kind::Table;
		table.content = started->rawMarkdown;
		table.tableHeaders = started->headers;
		table.tableAlignments = started->alignments;
		startBlock(blocks, std::move(table));
		return;
	}
	if(const auto* row = std::get_if<TableSplitter::TableRowAppended>(&event))
	{
		Block& table = blocks.last();
		table.content += u'\n' + row->rawLine;
		table.tableRows.append(row->cells);
		return;
	}
	if(std::holds_alternative<TableSplitter::TableClosed>(event))
	{
		if(!blocks.isEmpty() && blocks.last().kind == Block::Kind::Table)
		{
			blocks.last().streaming = false;
		}
		return;
	}

	const bool continuesLast = !blocks.isEmpty() && blocks.last().kind == Block::Kind::Markdown && blocks.last().streaming;
	if(!continuesLast)
	{
		Block markdown = identity;
		markdown.kind = Block::Kind::Markdown;
		startBlock(blocks, std::move(markdown));
	}
	blocks.last().content += std::get<TableSplitter::TextAppended>(event).text;
}

void applyMathEvent(QList<Block>& blocks, TextSplitter& splitter, const MathSplitter::Event& event, const Block& identity)
{
	if(std::holds_alternative<MathSplitter::MathOpened>(event))
	{
		for(const TableSplitter::Event& tableEvent : splitter.table.finish())
		{
			applyTableEvent(blocks, tableEvent, identity);
		}
		splitter.inMath = true;
		Block math = identity;
		math.kind = Block::Kind::Math;
		startBlock(blocks, std::move(math));
		return;
	}
	if(std::holds_alternative<MathSplitter::MathClosed>(event))
	{
		splitter.inMath = false;
		if(!blocks.isEmpty() && blocks.last().kind == Block::Kind::Math)
		{
			blocks.last().streaming = false;
		}
		return;
	}

	const QString& text = std::get<MathSplitter::TextAppended>(event).text;
	if(splitter.inMath)
	{
		blocks.last().content += text;
		return;
	}
	for(const TableSplitter::Event& tableEvent : splitter.table.feed(text))
	{
		applyTableEvent(blocks, tableEvent, identity);
	}
}

void applySplitEvent(QList<Block>& blocks, TextSplitter& splitter, const FenceSplitter::Event& event, const Block& identity)
{
	if(const auto* opened = std::get_if<FenceSplitter::CodeOpened>(&event))
	{
		for(const MathSplitter::Event& mathEvent : splitter.math.finish())
		{
			applyMathEvent(blocks, splitter, mathEvent, identity);
		}
		for(const TableSplitter::Event& tableEvent : splitter.table.finish())
		{
			applyTableEvent(blocks, tableEvent, identity);
		}
		splitter.inCode = true;
		Block code = identity;
		code.kind = Block::Kind::Code;
		code.language = opened->language;
		startBlock(blocks, std::move(code));
		return;
	}
	if(std::holds_alternative<FenceSplitter::CodeClosed>(event))
	{
		splitter.inCode = false;
		blocks.last().streaming = false;
		blocks.last().fenceClosed = true;
		return;
	}

	const QString& text = std::get<FenceSplitter::TextAppended>(event).text;
	if(splitter.inCode)
	{
		blocks.last().content += text;
		return;
	}
	for(const MathSplitter::Event& mathEvent : splitter.math.feed(text))
	{
		applyMathEvent(blocks, splitter, mathEvent, identity);
	}
}
Block::ImageRef imageRef(const proto::ImageData& image, const QString& name = {})
{
	return {.id = image.id.value_or(QString()), .mime = image.mime, .size = static_cast<qint64>(image.size.value_or(0)), .name = name};
}

QList<Block> toolBlocks(const MessageHeader& header, qsizetype index, const proto::ToolPart& tool)
{
	Block block = makeBlock(Block::Kind::Tool, header, index);
	block.content = tool.purpose.isEmpty() ? tool.name : tool.name + u' ' + tool.purpose;
	block.toolName = tool.name;
	block.purpose = tool.purpose;
	block.toolStateKind = tool.state;
	block.callId = tool.callId;
	block.output = tool.output.value_or(QString());
	block.streaming = !proto::isFinal(tool.state);
	block.failed = tool.state == proto::ToolState::Error || tool.state == proto::ToolState::Denied;
	if(tool.time != 0)
	{
		block.time = tool.time; // when the call started, not the message
	}
	block.timeEnd = tool.timeEnd.value_or(0);
	block.runAt = tool.runAt.value_or(0);
	block.meta = tool.meta.toObject();
	block.liveOutput = block.meta.take(LiveOutputKey).toString();
	const QJsonValue warningsValue = block.meta.value("warnings"_L1);
	if(warningsValue.isArray())
	{
		for(const QJsonValue& item : warningsValue.toArray())
		{
			if(item.isString())
			{
				block.warnings.append(item.toString());
			}
		}
	}
	for(const proto::ImageData& image : tool.images)
	{
		block.images.append(imageRef(image));
	}
	if(tool.input.isObject())
	{
		block.inputJson = QString::fromUtf8(QJsonDocument(tool.input.toObject()).toJson(QJsonDocument::Indented));
	}
	else if(tool.input.isArray())
	{
		block.inputJson = QString::fromUtf8(QJsonDocument(tool.input.toArray()).toJson(QJsonDocument::Indented));
	}
	else
	{
		block.rawInput = tool.rawInput; // still streaming
	}
	return {block};
}

QList<Block> textBlocks(const MessageHeader& header, qsizetype index, const QString& text, bool streaming, TextSplitter& splitter)
{
	QList<Block> blocks;
	const Block identity = makeBlock(Block::Kind::Markdown, header, index);
	for(const FenceSplitter::Event& event : splitter.fence.feed(text))
	{
		applySplitEvent(blocks, splitter, event, identity);
	}
	if(!streaming)
	{
		for(const FenceSplitter::Event& event : splitter.fence.finish())
		{
			applySplitEvent(blocks, splitter, event, identity);
		}
		for(const MathSplitter::Event& mathEvent : splitter.math.finish())
		{
			applyMathEvent(blocks, splitter, mathEvent, identity);
		}
		for(const TableSplitter::Event& tableEvent : splitter.table.finish())
		{
			applyTableEvent(blocks, tableEvent, identity);
		}
		if(!blocks.isEmpty())
		{
			blocks.last().streaming = false;
		}
	}
	if(!streaming && header.role == proto::Role::Assistant && header.timeEnd && !header.error)
	{
		const bool hasImages = text.contains(u"![");
		const QString revision = hasImages ? QString::fromLatin1(QCryptographicHash::hash(text.toUtf8(), QCryptographicHash::Sha256).toHex()) : QString();
		const QVariant references = hasImages ? QVariant::fromValue(ImageReferences{text, revision}) : QVariant();
		for(qsizetype i = 0; i < blocks.size(); ++i)
		{
			Block& block = blocks[i];
			if(block.kind != Block::Kind::Markdown && block.kind != Block::Kind::Table)
			{
				continue;
			}
			block.timeEnd = *header.timeEnd;
			if(block.content.contains(u"!["))
			{
				block.previewContext = {{u"segment"_s, static_cast<int>(i)}, {u"references"_s, references}, {u"revision"_s, revision}};
			}
		}
	}
	return blocks;
}

QList<Block> reasoningBlocks(const MessageHeader& header, qsizetype index, const proto::ReasoningPart& reasoning, bool streaming)
{
	const bool hasContent = !reasoning.text.isEmpty() || streaming;
	if(!hasContent)
	{
		return {}; // e.g. a part that only carries provider data
	}
	Block block = makeBlock(Block::Kind::Reasoning, header, index);
	block.content = reasoning.text;
	block.streaming = streaming;
	return {block};
}

} // namespace

QString sourceName(std::optional<proto::MessageSource::Kind> kind)
{
	using Kind = proto::MessageSource::Kind;
	if(!kind)
	{
		return {};
	}
	switch(*kind)
	{
	case Kind::Human:
		return u"human"_s;
	case Kind::Peer:
		return u"peer"_s;
	case Kind::Spawn:
		return u"spawn"_s;
	case Kind::Reminder:
		return u"reminder"_s;
	case Kind::Compaction:
		return u"compaction"_s;
	case Kind::Shell:
		return u"shell"_s;
	case Kind::Instructions:
		return u"instructions"_s;
	}
	Q_UNREACHABLE_RETURN(QString());
}

bool isTurnSourceKind(std::optional<proto::MessageSource::Kind> kind)
{
	using Kind = proto::MessageSource::Kind;
	return kind == Kind::Human || kind == Kind::Peer || kind == Kind::Spawn;
}

bool isTurnSourceKindName(QStringView name)
{
	return name.isEmpty() || isTurnSourceKind(sourceKindFromName(name));
}

std::optional<proto::MessageSource::Kind> sourceKindFromName(QStringView name)
{
	using Kind = proto::MessageSource::Kind;
	if(name == "human"_L1)
	{
		return Kind::Human;
	}
	if(name == "peer"_L1)
	{
		return Kind::Peer;
	}
	if(name == "spawn"_L1)
	{
		return Kind::Spawn;
	}
	if(name == "reminder"_L1)
	{
		return Kind::Reminder;
	}
	if(name == "compaction"_L1)
	{
		return Kind::Compaction;
	}
	if(name == "shell"_L1)
	{
		return Kind::Shell;
	}
	if(name == "instructions"_L1)
	{
		return Kind::Instructions;
	}
	return std::nullopt;
}

QString toolStateName(std::optional<proto::ToolState> state)
{
	using State = proto::ToolState;
	if(!state)
	{
		return {};
	}
	switch(*state)
	{
	case State::Streaming:
		return u"streaming"_s;
	case State::AwaitingPermission:
		return u"awaiting_permission"_s;
	case State::Delayed:
		return u"delayed"_s;
	case State::Running:
		return u"running"_s;
	case State::Done:
		return u"done"_s;
	case State::Error:
		return u"error"_s;
	case State::Denied:
		return u"denied"_s;
	case State::Cancelled:
		return u"cancelled"_s;
	}
	Q_UNREACHABLE_RETURN(QString());
}

QString kindName(Block::Kind kind)
{
	switch(kind)
	{
	case Block::Kind::User:
		return u"user"_s;
	case Block::Kind::Reasoning:
		return u"reasoning"_s;
	case Block::Kind::Markdown:
		return u"markdown"_s;
	case Block::Kind::Table:
		return u"table"_s;
	case Block::Kind::Code:
		return u"code"_s;
	case Block::Kind::Math:
		return u"math"_s;
	case Block::Kind::Tool:
		return u"tool"_s;
	case Block::Kind::Error:
		return u"error"_s;
	case Block::Kind::Image:
		return u"image"_s;
	case Block::Kind::Meta:
		return u"meta"_s;
	}
	Q_UNREACHABLE_RETURN(QString());
}

bool isEnded(const MessageHeader& header)
{
	return header.role == proto::Role::User || header.timeEnd.has_value() || header.error.has_value();
}

bool isPartStreaming(const MessageHeader& header, const proto::Part& part, bool isLast)
{
	if(const auto* tool = std::get_if<proto::ToolPart>(&part))
	{
		return !proto::isFinal(tool->state);
	}
	if(isEnded(header))
	{
		return false;
	}
	if(const auto* reasoning = std::get_if<proto::ReasoningPart>(&part))
	{
		return isLast && !reasoning->timeEnd.has_value();
	}
	return std::holds_alternative<proto::TextPart>(part) && isLast;
}

QList<Block> assistantPartBlocks(const MessageHeader& header, qsizetype index, const proto::Part& part, bool streaming, TextSplitter& splitter)
{
	if(const auto* text = std::get_if<proto::TextPart>(&part))
	{
		return textBlocks(header, index, text->text, streaming, splitter);
	}
	if(const auto* reasoning = std::get_if<proto::ReasoningPart>(&part))
	{
		return reasoningBlocks(header, index, *reasoning, streaming);
	}
	if(const auto* tool = std::get_if<proto::ToolPart>(&part))
	{
		return toolBlocks(header, index, *tool);
	}
	return {}; // images and unknown parts have no place in an assistant turn
}

void feedText(QList<Block>& blocks, TextSplitter& splitter, const MessageHeader& header, qsizetype index, QStringView delta)
{
	const Block identity = makeBlock(Block::Kind::Markdown, header, index);
	for(const FenceSplitter::Event& event : splitter.fence.feed(delta))
	{
		applySplitEvent(blocks, splitter, event, identity);
	}
}

QList<Block> userBlocks(const MessageHeader& header, const QList<proto::Part>& parts)
{
	QStringList texts;
	QList<Block> images;
	for(qsizetype index = 0; index < parts.size(); ++index)
	{
		if(const auto* text = std::get_if<proto::TextPart>(&parts.at(index)))
		{
			texts.append(text->text);
		}
		else if(const auto* image = std::get_if<proto::ImagePart>(&parts.at(index)))
		{
			Block block = makeBlock(Block::Kind::Image, header, index);
			block.content = image->name.value_or(image->image.mime);
			block.images = {imageRef(image->image, image->name.value_or(QString()))};
			images.append(block);
		}
	}

	QList<Block> blocks;
	if(!texts.isEmpty() || images.isEmpty() || header.goalContext.has_value())
	{
		Block user = makeBlock(Block::Kind::User, header, 0);
		user.content = texts.join(u"\n\n"_s);
		if(header.goalContext)
		{
			user.goalContextText = header.goalContext->text;
			user.goalImageCount = static_cast<int>(header.goalContext->images.size());
		}
		blocks.append(user);
	}
	blocks.append(images);
	return blocks;
}

QList<Block> errorBlocks(const MessageHeader& header)
{
	const bool showsError = header.error && header.error->compare(AbortedError, Qt::CaseInsensitive) != 0;
	if(!showsError)
	{
		return {};
	}
	Block block = makeBlock(Block::Kind::Error, header, NotAPart);
	block.content = *header.error;
	return {block};
}

QList<Block> metaBlocks(const MessageHeader& header)
{
	if(header.source.kind == proto::MessageSource::Kind::Compaction
	   || header.source.kind == proto::MessageSource::Kind::Peer
	   || header.source.kind == proto::MessageSource::Kind::Spawn
	   || header.source.kind == proto::MessageSource::Kind::Instructions)
	{
		return {};
	}
	Block block = makeBlock(Block::Kind::Meta, header, NotAPart);
	block.timeEnd = header.timeEnd.value_or(0);
	block.agent = header.agent.value_or(QString());
	if(header.model)
	{
		const auto& ref = *header.model;
		block.modelId = (!ref.provider.isEmpty() && !ref.model.isEmpty()) ? ref.provider + u'/' + ref.model : ref.model;
		block.variant = ref.variant.value_or(QString());
	}
	if(header.usage)
	{
		block.tokensIn = header.usage->input + header.usage->cacheRead + header.usage->cacheWrite;
		block.tokensOut = header.usage->output;
	}
	const bool aborted = header.error && header.error->compare(AbortedError, Qt::CaseInsensitive) == 0;
	block.interrupted = aborted;
	block.errored = header.error && !aborted;
	block.human = header.role == proto::Role::User && header.source.kind == proto::MessageSource::Kind::Human;
	return {block};
}

QString partialPurpose(const QString& rawInput)
{
	static const QLatin1StringView Key = "\"purpose\""_L1;
	const qsizetype key = rawInput.indexOf(Key);
	if(key < 0)
	{
		return {};
	}

	QStringView rest = QStringView(rawInput).mid(key + Key.size()).trimmed();
	if(!rest.startsWith(u':'))
	{
		return {};
	}
	rest = rest.mid(1).trimmed();
	if(!rest.startsWith(u'"'))
	{
		return {};
	}

	// Line breaks and tabs would break the one-line title.
	QString purpose;
	bool escaped = false;
	for(const QChar ch : rest.mid(1))
	{
		if(escaped)
		{
			purpose += (ch == u'n' || ch == u't') ? u' ' : ch;
			escaped = false;
		}
		else if(ch == u'\\')
		{
			escaped = true;
		}
		else if(ch == u'"')
		{
			break;
		}
		else
		{
			purpose += ch;
		}
	}
	return purpose;
}

QString stripSessionEnvelope(proto::MessageSource::Kind source, const QString& text)
{
	QLatin1StringView headerPrefix;
	QLatin1StringView footerPrefix;
	switch(source)
	{
	case proto::MessageSource::Kind::Peer:
		headerPrefix = "[Message from session"_L1;
		footerPrefix = "[Reply with send_message"_L1;
		break;
	case proto::MessageSource::Kind::Spawn:
		headerPrefix = "[Session created by"_L1;
		footerPrefix = "[When you finish or get blocked"_L1;
		break;
	default:
		return text;
	}

	const QStringList lines = text.split(u'\n');
	const auto trimCr = [](QStringView line) {
		return line.endsWith(u'\r') ? line.chopped(1) : line;
	};
	const auto isBlank = [&trimCr](QStringView line) {
		return trimCr(line).trimmed().isEmpty();
	};

	qsizetype first = 0;
	while(first < lines.size() && isBlank(lines.at(first)))
	{
		++first;
	}
	if(first < lines.size() && trimCr(lines.at(first)).trimmed().startsWith(headerPrefix))
	{
		++first;
	}

	qsizetype last = lines.size();
	while(last > first && isBlank(lines.at(last - 1)))
	{
		--last;
	}
	if(last > first && trimCr(lines.at(last - 1)).trimmed().startsWith(footerPrefix))
	{
		--last;
	}

	while(first < last && isBlank(lines.at(first)))
	{
		++first;
	}
	while(last > first && isBlank(lines.at(last - 1)))
	{
		--last;
	}

	if(first >= last)
	{
		return text;
	}
	QStringList kept;
	kept.reserve(last - first);
	for(qsizetype i = first; i < last; ++i)
	{
		kept.append(trimCr(lines.at(i)).toString());
	}
	return kept.join(u'\n');
}

QList<Block> parseRichBlocks(const QString& text)
{
	TextSplitter splitter;
	return textBlocks(MessageHeader{}, 0, text, false, splitter);
}

QVariantList buildRichSegments(const QString& sourceText)
{
	QVariantList segments;
	if(sourceText.isEmpty())
	{
		return segments;
	}
	const QList<Block> parsed = parseRichBlocks(sourceText);
	segments.reserve(parsed.size());
	for(const Block& seg : parsed)
	{
		QVariantMap entry;
		entry.insert(u"kind"_s, kindName(seg.kind));
		entry.insert(u"content"_s, seg.content);
		entry.insert(u"language"_s, seg.language);
		if(seg.kind == Block::Kind::Code)
		{
			entry.insert(u"fenceClosed"_s, seg.fenceClosed);
		}
		if(seg.kind == Block::Kind::Table)
		{
			QVariantList rows;
			rows.reserve(seg.tableRows.size());
			for(const QStringList& row : seg.tableRows)
			{
				rows.append(row);
			}
			entry.insert(u"tableHeaders"_s, seg.tableHeaders);
			entry.insert(u"tableAlignments"_s, seg.tableAlignments);
			entry.insert(u"tableRows"_s, rows);
		}
		else
		{
			entry.insert(u"tableHeaders"_s, QStringList{});
			entry.insert(u"tableAlignments"_s, QStringList{});
			entry.insert(u"tableRows"_s, QVariantList{});
		}
		segments.append(std::move(entry));
	}
	return segments;
}

namespace
{

QString unescapeXml(QStringView raw)
{
	QString out;
	out.reserve(raw.size());
	qsizetype pos = 0;
	while(pos < raw.size())
	{
		const qsizetype amp = raw.indexOf(u'&', pos);
		if(amp < 0)
		{
			out.append(raw.mid(pos));
			break;
		}
		out.append(raw.mid(pos, amp - pos));
		const QStringView tail = raw.mid(amp);
		if(tail.startsWith("&quot;"_L1))
		{
			out.append(u'"');
			pos = amp + 6;
		}
		else if(tail.startsWith("&apos;"_L1))
		{
			out.append(u'\'');
			pos = amp + 6;
		}
		else if(tail.startsWith("&lt;"_L1))
		{
			out.append(u'<');
			pos = amp + 4;
		}
		else if(tail.startsWith("&gt;"_L1))
		{
			out.append(u'>');
			pos = amp + 4;
		}
		else if(tail.startsWith("&amp;"_L1))
		{
			out.append(u'&');
			pos = amp + 5;
		}
		else
		{
			out.append(u'&');
			pos = amp + 1;
		}
	}
	return out;
}

QString xmlAttr(QStringView attrs, QLatin1StringView name)
{
	qsizetype pos = 0;
	while(pos < attrs.size())
	{
		while(pos < attrs.size() && attrs.at(pos).isSpace())
		{
			++pos;
		}
		const qsizetype eq = attrs.indexOf(u'=', pos);
		if(eq < 0)
		{
			break;
		}
		const QStringView key = attrs.mid(pos, eq - pos).trimmed();
		pos = eq + 1;
		if(pos >= attrs.size() || attrs.at(pos) != u'"')
		{
			break;
		}
		const qsizetype endQuote = attrs.indexOf(u'"', pos + 1);
		if(endQuote < 0)
		{
			break;
		}
		if(key == name)
		{
			return unescapeXml(attrs.mid(pos + 1, endQuote - pos - 1));
		}
		pos = endQuote + 1;
	}
	return {};
}

qsizetype findNextTag(QStringView text, qsizetype from, QLatin1StringView tagName)
{
	qsizetype pos = from;
	while(pos < text.size())
	{
		const qsizetype idx = text.indexOf(tagName, pos);
		if(idx < 0)
		{
			return -1;
		}
		const qsizetype after = idx + tagName.size();
		if(after < text.size() && (text.at(after).isSpace() || text.at(after) == u'>'))
		{
			return idx;
		}
		pos = after;
	}
	return -1;
}

qsizetype findTagEnd(QStringView text, qsizetype from)
{
	bool inQuote = false;
	for(qsizetype i = from; i < text.size(); ++i)
	{
		const QChar ch = text.at(i);
		if(ch == u'"')
		{
			inQuote = !inQuote;
		}
		else if(ch == u'>' && !inQuote)
		{
			return i;
		}
	}
	return -1;
}

} // namespace

QVariantList parseGoalSections(const QString& text)
{
	QVariantList entries;
	const QStringView trimmed = QStringView(text).trimmed();
	if(trimmed.isEmpty())
	{
		return entries;
	}

	static constexpr QLatin1StringView goalOpen = "<session_goal>"_L1;
	static constexpr QLatin1StringView goalClose = "</session_goal>"_L1;
	QStringView scope = trimmed;
	const qsizetype outerOpen = trimmed.indexOf(goalOpen);
	const qsizetype outerClose = trimmed.lastIndexOf(goalClose);
	if(outerOpen >= 0 && outerClose > outerOpen)
	{
		scope = trimmed.mid(outerOpen + goalOpen.size(), outerClose - (outerOpen + goalOpen.size()));
	}

	static constexpr QLatin1StringView textOpen = "<text"_L1;
	static constexpr QLatin1StringView textClose = "</text>"_L1;
	static constexpr QLatin1StringView fileOpen = "<file"_L1;
	static constexpr QLatin1StringView fileClose = "</file>"_L1;

	qsizetype pos = 0;
	while(pos < scope.size())
	{
		const qsizetype nextText = findNextTag(scope, pos, textOpen);
		const qsizetype nextFile = findNextTag(scope, pos, fileOpen);
		if(nextText < 0 && nextFile < 0)
		{
			break;
		}
		const bool pickText = nextText >= 0 && (nextFile < 0 || nextText < nextFile);
		const qsizetype tagStart = pickText ? nextText : nextFile;
		const QLatin1StringView openName = pickText ? textOpen : fileOpen;
		const QLatin1StringView closeTag = pickText ? textClose : fileClose;
		const qsizetype tagEnd = findTagEnd(scope, tagStart + openName.size());
		if(tagEnd < 0)
		{
			break;
		}
		const qsizetype bodyStart = tagEnd + 1;
		const qsizetype closePos = scope.indexOf(closeTag, bodyStart);
		if(closePos < 0)
		{
			break;
		}
		const QString body = scope.mid(bodyStart, closePos - bodyStart).trimmed().toString();
		if(pickText)
		{
			if(!body.isEmpty())
			{
				entries.append(QVariantMap{
					{u"isText"_s, true},
					{u"path"_s, QString()},
					{u"omitted"_s, QString()},
					{u"bytes"_s, QString()},
					{u"body"_s, body},
				});
			}
		}
		else
		{
			const QStringView attrs = scope.mid(tagStart + openName.size(), tagEnd - (tagStart + openName.size()));
			entries.append(QVariantMap{
				{u"isText"_s, false},
				{u"path"_s, xmlAttr(attrs, "path"_L1)},
				{u"omitted"_s, xmlAttr(attrs, "omitted"_L1)},
				{u"bytes"_s, xmlAttr(attrs, "bytes"_L1)},
				{u"body"_s, body},
			});
		}
		pos = closePos + closeTag.size();
	}

	if(entries.isEmpty())
	{
		entries.append(QVariantMap{
			{u"isText"_s, true},
			{u"path"_s, QString()},
			{u"omitted"_s, QString()},
			{u"bytes"_s, QString()},
			{u"body"_s, trimmed.toString()},
		});
	}
	return entries;
}

QVariantList parseInstructionSections(const QString& text)
{
	QVariantList entries;
	const QStringView trimmed = QStringView(text).trimmed();
	if(trimmed.isEmpty())
	{
		return entries;
	}

	static constexpr QLatin1StringView instrOpen = "<instructions"_L1;
	static constexpr QLatin1StringView instrClose = "</instructions>"_L1;
	qsizetype pos = 0;
	while(pos < trimmed.size())
	{
		const qsizetype tagStart = findNextTag(trimmed, pos, instrOpen);
		if(tagStart < 0)
		{
			break;
		}
		const qsizetype tagEnd = findTagEnd(trimmed, tagStart + instrOpen.size());
		if(tagEnd < 0)
		{
			break;
		}
		const qsizetype bodyStart = tagEnd + 1;
		const qsizetype closePos = trimmed.indexOf(instrClose, bodyStart);
		if(closePos < 0)
		{
			break;
		}
		const QStringView attrs = trimmed.mid(tagStart + instrOpen.size(), tagEnd - (tagStart + instrOpen.size()));
		const QString body = trimmed.mid(bodyStart, closePos - bodyStart).trimmed().toString();
		entries.append(QVariantMap{
			{u"path"_s, xmlAttr(attrs, "path"_L1)},
			{u"omitted"_s, xmlAttr(attrs, "omitted"_L1)},
			{u"bytes"_s, xmlAttr(attrs, "bytes"_L1)},
			{u"body"_s, body},
		});
		pos = closePos + instrClose.size();
	}

	if(entries.isEmpty())
	{
		entries.append(QVariantMap{
			{u"path"_s, QString()},
			{u"omitted"_s, QString()},
			{u"bytes"_s, QString()},
			{u"body"_s, trimmed.toString()},
		});
	}
	return entries;
}

} // namespace refgui::session
