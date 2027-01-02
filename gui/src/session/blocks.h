#pragma once

#include "proto/types.h"
#include "session/fence_splitter.h"
#include "session/math_splitter.h"
#include "session/table_splitter.h"
#include <QJsonObject>
#include <QList>
#include <QMap>
#include <QString>
#include <QVariantList>

#include <optional>

namespace refgui::session
{

// One row of the conversation: the unit the QML delegates draw. A message turns into
// one or more blocks; the identity fields tell which message and part a block came from.
struct Block
{
	enum class Kind
	{
		User,
		Reasoning,
		Markdown,
		Table,
		Code,
		Math,
		Tool,
		Error,
		Image,
		Meta, // the line under a message: time, agent, tokens, actions
	};
	struct ImageRef
	{
		QString id{};
		QString mime{};
		qint64 size = 0; // bytes
		QString name{};

		bool operator==(const ImageRef&) const = default;
	};

	Kind kind = Kind::Markdown;
	QString content{};
	QString language{};
	bool fenceClosed = false;
	QStringList tableHeaders{};
	QStringList tableAlignments{};
	QList<QStringList> tableRows{};
	QVariantMap previewContext{};
	mutable QMap<int, QVariantList> previewImages{}; // cell in reading order, then occurrence
	QString output{};
	bool streaming = false;
	bool failed = false;

	QString messageId{};
	qsizetype partIndex = 0;
	std::optional<proto::MessageSource::Kind> sourceKind{}; // user blocks only
	QString sender{}; // peer and spawn: the name of the session that sent it
	QString senderId{}; // peer and spawn: the id of the session that sent it
	QString peerMessageId{}; // peer: the id of the message in the source session
	QString goalContextText{}; // injected <session_goal> snapshot on first prompt of an epoch
	int goalImageCount = 0;
	QStringList instructionPaths{}; // instructions blocks: loaded AGENTS.md/CLAUDE.md paths
	qint64 time = 0;

	// Tool blocks.
	QString toolName{};
	QString purpose{};
	std::optional<proto::ToolState> toolStateKind{};
	QString inputJson{};
	QString rawInput{}; // only while the arguments are not valid JSON yet
	QString callId{};
	qint64 timeEnd = 0; // 0 while running
	qint64 runAt = 0;   // Delayed: when execution starts
	QJsonObject meta{}; // display extras of the tool (diff, exit code, ...), without the live output
	QString liveOutput{};
	QStringList warnings{}; // edit warnings from meta.warnings

	// Image blocks have one entry, tool blocks all the images of the result.
	QList<ImageRef> images{};

	// Meta blocks, which also use `time` and `timeEnd` of the message.
	QString agent{};
	QString modelId{};
	QString variant{};
	quint64 tokensIn = 0; // input including cache reads and writes
	quint64 tokensOut = 0;
	bool interrupted = false; // the user stopped the turn
	bool errored = false;
	bool human = false; // typed by the user, so it can be undone

	// Set by the model from the position of the last compaction, never by the builders.
	bool stale = false;        // before the last compaction: no longer sent to the model
	bool contextStart = false; // the last compaction, with older messages above it

	quint64 seq = 0;
	struct RichBlocksCache
	{
		mutable bool populated = false;
		mutable Block::Kind kind = Block::Kind::Markdown;
		mutable std::optional<proto::MessageSource::Kind> sourceKind{};
		mutable QString toolName{};
		mutable QString source{};
		mutable QVariantList segments{};

		bool operator==(const RichBlocksCache&) const { return true; }
	};
	RichBlocksCache richBlocksCache{};

	bool operator==(const Block&) const = default;
};

QString kindName(Block::Kind kind);
// The names the views get: "human", "peer", "spawn", "reminder", "compaction", "shell" or "instructions"; empty for none.
QString sourceName(std::optional<proto::MessageSource::Kind> kind);
std::optional<proto::MessageSource::Kind> sourceKindFromName(QStringView name);
bool isTurnSourceKind(std::optional<proto::MessageSource::Kind> kind);
bool isTurnSourceKindName(QStringView name);
// The wire name of the state, e.g. "awaiting_permission"; empty for none.
QString toolStateName(std::optional<proto::ToolState> state);
// Strips the leading header and trailing instruction lines added by the peer/spawn
// protocol envelope; returns the original text unchanged if stripping leaves nothing.
QString stripSessionEnvelope(proto::MessageSource::Kind source, const QString& text);

// Splits complete Markdown text through FenceSplitter -> MathSplitter -> TableSplitter
// (`streaming = false`), matching assistant reply parsing.
QList<Block> parseRichBlocks(const QString& text);
// Converts Markdown into the segment list expected by `RichContent.qml`.
QVariantList buildRichSegments(const QString& sourceText);

// Parses `<session_goal>` XML into [{isText, path, omitted, bytes, body}] entries (falls back to one text entry).
QVariantList parseGoalSections(const QString& text);
// Parses `<instructions>` XML into [{path, omitted, bytes, body}] entries (falls back to one entry).
QVariantList parseInstructionSections(const QString& text);
// A message without its parts: what the blocks of its parts have in common.
using MessageHeader = proto::Message;

// True once nothing more will be streamed into the message.
bool isEnded(const MessageHeader& header);

// Whether the part is still receiving content. Of the text and reasoning parts, only the last one streams.
bool isPartStreaming(const MessageHeader& header, const proto::Part& part, bool isLast);

// Splits streamed Markdown text into Markdown prose, Table blocks, and fenced Code blocks.
struct TextSplitter
{
	FenceSplitter fence{false};
	TableSplitter table{};
	bool inCode = false;
	MathSplitter math{};
	bool inMath = false;
};

// All blocks of an assistant part. `splitter` is fresh and left in the state that
// follows the part's text, so that more text can be fed with `feedText`.
QList<Block> assistantPartBlocks(const MessageHeader& header, qsizetype index, const proto::Part& part, bool streaming, TextSplitter& splitter);

// Adds streamed text to the blocks of a part that is still streaming, as built by
// `assistantPartBlocks`.
void feedText(QList<Block>& blocks, TextSplitter& splitter, const MessageHeader& header, qsizetype index, QStringView delta);
// A user message is one block of its text, plus one per image.
QList<Block> userBlocks(const MessageHeader& header, const QList<proto::Part>& parts);

// The error that ended an assistant message, if it is one worth showing.
QList<Block> errorBlocks(const MessageHeader& header);

// The line under a message. A compaction summary has none: its divider says it all.
QList<Block> metaBlocks(const MessageHeader& header);

// The `purpose` value in tool arguments that are still streaming, as far as it has arrived.
QString partialPurpose(const QString& rawInput);

} // namespace refgui::session
