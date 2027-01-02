// Adapted from an early version of LightBlueCube/qutie
#pragma once

#include "proto/types.h"
#include "session/blocks.h"

#include <QAbstractListModel>
#include <QHash>
#include <QSet>

#include <optional>

namespace refgui::session
{

// The conversation as a flat list of blocks in display order.
//
//   user        "Fix the build"
//   reasoning   "The error says ..."
//   markdown    "The QML module is missing a file:"
//   code        "qt_add_qml_module(...)"        language = "cmake"
//   tool        "bash ctest"                    toolState, output, failed
//   error       "Connection failed: ..."
//   image       "logo.png"                      images
//   meta        the line under a message        time, agent, tokens
//
// A message is split into blocks because each kind has its own delegate (a code
// block needs a dedicated highlighted TextEdit) and animates independently.
//
// The model holds a contiguous sliding window of real messages [loadedStart, loadedEnd)
// out of `totalMessages` in the session. Rows are inserted, removed and updated in place.
class ConversationModel : public QAbstractListModel
{
	Q_OBJECT

public:
	enum Role
	{
		KindRole = Qt::UserRole + 1, // "user", "reasoning", "markdown", "table", "math", "code", "tool", "error", "image" or "meta"
		ContentRole,                 // text; for a tool block, its title; for an image, its name; for a table, raw markdown
		LanguageRole,                // code blocks: the fence's language, may be empty
		TableHeadersRole,            // table blocks: header cell strings
		TableAlignmentsRole,         // table blocks: "left", "center" or "right" per column
		TableRowsRole,               // table blocks: list of row cell string lists
		RichBlocksRole,              // peer, spawn, compaction and cross-session tool blocks: parsed rich content segments
		StreamingRole,               // still receiving content; for a tool block, not finished
		OutputRole,                  // tool blocks
		FailedRole,                  // tool blocks
		MessageIdRole,
		PartIndexRole, // index of the part in its message, -1 for a block of the message itself
		SourceRole,    // user blocks, see Block::source
		SenderRole,
		SenderIdRole,
		PeerMessageIdRole,
		OpensTurnRole, // a user block that starts a new turn, with a gap above it
		TimeRole,      // unix epoch milliseconds
		ToolNameRole,
		PurposeRole,
		ToolStateRole, // the wire name of the tool state
		InputJsonRole, // the arguments, formatted
		RawInputRole,  // the arguments while they are still streaming
		CallIdRole,
		TimeEndRole,   // tool, meta and successfully finished assistant prose
		PreviewContextRole,
		RunAtRole,     // delayed tool blocks: when the tool starts
		MetaRole,      // tool blocks: display extras of the tool as a map
		LiveOutputRole,
		WarningsRole,
		PermissionPreviewRole,
		ImagesRole,    // list of {id, mime, size, name}
		AgentRole,     // meta blocks from here on
		ModelIdRole,
		VariantRole,
		TokensInRole,
		TokensOutRole,
		InterruptedRole,
		ErroredRole,
		HumanRole,
		StaleRole,        // before the last compaction
		ContextStartRole, // the last compaction, with older messages above it
		ExpandedRole,     // reasoning, tool, compaction, peer and spawn blocks: unfolded
		ShowAllRole,      // tool blocks: the whole output instead of a preview
		SeqRole,          // 0-based absolute message sequence index in the session
		TightAfterRole,          // followed directly by its message's meta row
		FollowedByReasoningRole, // followed directly by a reasoning block
		GoalContextTextRole,     // user blocks: injected <session_goal> snapshot text
		GoalImageCountRole,      // user blocks: number of images attached to the goal snapshot
		GoalEntriesRole,         // user blocks: parsed <session_goal> sections
		InstructionPathsRole,    // instructions blocks: loaded file paths
		InstructionEntriesRole,  // instructions blocks: parsed <instructions> sections
		FenceClosedRole,         // code blocks: explicitly closed by a matching closing fence
	};

	static constexpr qsizetype DefaultWindowSize = 50;
	static constexpr qsizetype UnlimitedPageSize = 100;
	static constexpr qsizetype MaxServerPageSize = 1000;
	static_assert(DefaultWindowSize <= MaxServerPageSize);
	static_assert(UnlimitedPageSize <= MaxServerPageSize);

	explicit ConversationModel(QObject* parent = nullptr);

	// What the tool calls ask of the user, for the keys and the status line.
	struct ToolSummary
	{
		qsizetype awaitingPermission = 0;
		QString oldestAwaitingCallId; // the request the keys answer
		bool lastToolDelayed = false; // the newest tool call waits out its start delay
		QString lastDelayedCallId;    // the delayed tool call when lastToolDelayed is true

		bool operator==(const ToolSummary&) const = default;
	};
	const ToolSummary& toolSummary() const { return m_toolSummary; }

	// The error of the session that belongs to no message. It is the last row, unless the last
	// message ended with the same error: that one shows it already. An empty text removes it.
	void setTailError(const QString& text);
	const QString& tailError() const { return m_tailError; }

	// Whether reasoning and tool blocks are unfolded unless the user flipped them.
	void setDefaultExpansion(bool reasoning, bool tools);
	bool reasoningExpandedByDefault() const { return m_reasoningExpanded; }
	bool toolsExpandedByDefault() const { return m_toolsExpanded; }
	// Flips the block of the row against the default; the choice stays with the message part.
	Q_INVOKABLE void toggleExpanded(int row);
	Q_INVOKABLE void toggleShowAll(int row);

	int rowCount(const QModelIndex& parent = {}) const override;
	QVariant data(const QModelIndex& index, int role) const override;
	QHash<int, QByteArray> roleNames() const override;

	// Replaces the whole history.
	void reset(const QList<proto::Message>& messages,
	           quint64 totalMessages = 0,
	           quint64 startSeq = 0,
	           std::optional<quint64> lastCompactionSeq = std::nullopt);
	// Replaces the history of the same session: rows that stay as they are are left alone, the
	// rest is removed and inserted, so a view can animate what changed.
	void replaceHistory(const QList<proto::Message>& messages,
	                    quint64 totalMessages = 0,
	                    quint64 startSeq = 0,
	                    std::optional<quint64> lastCompactionSeq = std::nullopt);
	// Prepends older messages at the front of the window and trims excess ended messages from the tail.
	// Returns the IDs of any evicted tail messages.
	QStringList prependPage(const QList<proto::Message>& older, quint64 startSeq);
	QStringList prependMessages(const QList<proto::Message>& older);
	// Appends newer messages at the end of the window and trims excess ended messages from the head.
	// Returns the IDs of any evicted head messages.
	QStringList appendPage(const QList<proto::Message>& newer, quint64 startSeq);
	// Trims ended messages from the head down to `keepCount` (no-op when window is unlimited).
	QStringList trimToTail(qsizetype keepCount);
	QStringList trimToTail() { return trimToTail(pageSize()); }

	void setMessageWindowSize(qsizetype size);
	qsizetype messageWindowSize() const { return m_windowSize; }
	bool isWindowUnlimited() const { return m_windowSize == 0; }
	qsizetype pageSize() const;
	qsizetype maxResident() const;

	quint64 loadedStart() const { return m_loadedStart; }
	quint64 loadedEnd() const { return m_loadedStart + static_cast<quint64>(m_messages.size()); }
	quint64 totalMessages() const { return m_totalMessages; }
	qsizetype messageCount() const { return m_messages.size(); }
	bool containsSeq(quint64 seq) const { return seq >= m_loadedStart && seq < loadedEnd(); }
	void noteExternalMessageAdded();
	std::optional<quint64> lastCompactionSeq() const { return m_lastCompactionSeq; }
	void noteExternalCompaction();
	void noteExternalMessageRemoved();
	void clampTotalToLoadedEnd();

	Q_INVOKABLE int firstRowForSeq(quint64 seq) const;
	Q_INVOKABLE int rowCountForSeq(quint64 seq) const;
	Q_INVOKABLE int seqForRow(int row) const;

	// Adds the message, or replaces the one with the same id.
	void setMessage(const proto::Message& message);
	// Replaces part `index` of a message, or appends it when `index` is the part count.
	// Returns false when the message is unknown.
	bool setPart(const QString& messageId, qsizetype index, const proto::Part& part);
	// Streams into part `index`. A part not seen yet is created first. Returns false
	// when the message is unknown.
	bool appendDelta(const QString& messageId, qsizetype index, const proto::Delta& delta);
	void removeMessage(const QString& messageId);
	void setPendingPermissions(const QList<proto::PermissionRequest>& requests);
	void setPermission(const proto::PermissionRequest& request);
	void resolvePermission(const QString& callId);

	// The message text as the copy button gives it: the text parts, apart by a blank line.
	std::optional<QString> messageText(const QString& messageId) const;
	// The id of the newest assistant message with text, empty when there is none.
	QString lastReplyId() const;
	// The id of the oldest message in the window, empty when there is none.
	QString firstMessageId() const;
	bool containsMessage(const QString& messageId) const { return indexOf(messageId) >= 0; }
	std::optional<quint64> seqOfMessage(const QString& messageId) const;
	std::optional<quint64> findToolMatchSeq(const QString& kind, const QString& needle) const;
	// The text of a text or reasoning part as shown, if there is one.
	std::optional<QString> partText(const QString& messageId, qsizetype index) const;
	// Number of parts of a message, -1 when it is unknown.
	qsizetype partCount(const QString& messageId) const;
	void setPreviewPacing(const QString& messageId, qsizetype partIndex, bool pacing);
	Q_INVOKABLE void setPreviewImages(int row, const QString& messageId, int partIndex, const QVariantList& entries);
	// All images across the conversation in display order, each as {id, mime, size, name}.
	QVariantList allImages(bool previews = true) const;

signals:
	void previewImagesChanged();
	void previewPartsEvicted(const QStringList& parts);
	void toolSummaryChanged();
	void windowChanged();
	void aboutToTrimHead();
	void trimmedHead(int removedRows);
	void aboutToPrependPage();
	void prependedPage();
	void messagesEvicted(const QStringList& messageIds);

private:
	struct PartNode
	{
		proto::Part part;
		qsizetype rows = 0;
		bool streaming = false;
		TextSplitter splitter{}; // follows the text of a streaming text part
	};
	struct MessageNode
	{
		MessageHeader header; // `parts` stays empty, see `parts` below
		QList<PartNode> parts;
		qsizetype partRows = 0;
		// Rows that belong to no part: the error of an assistant message, or all rows
		// of a user message.
		qsizetype ownRows = 0;

		qsizetype rows() const
		{
			return partRows + ownRows;
		}
	};

	static MessageNode makeNode(proto::Message message);

	qsizetype indexOf(const QString& messageId) const;
	qsizetype firstRowOf(qsizetype messageIndex) const;
	qsizetype firstRowOfPart(qsizetype messageIndex, qsizetype partIndex) const;

	// Builds the rows of a message, filling in the row counts.
	static QList<Block> buildRows(MessageNode& node);
	// The nodes of `messages` and the rows they show.
	struct Built
	{
		QList<MessageNode> nodes;
		QList<Block> rows;
	};
	static Built buildNodes(const QList<proto::Message>& messages, quint64 startSeq = 0);
	QStringList trimHeadCount(qsizetype maxTrim);
	QStringList trimHeadExcess();
	void updateRowSeqs(qsizetype fromMessageIndex);

	void rebuildPart(qsizetype messageIndex, qsizetype partIndex);
	void rebuildOwnRows(qsizetype messageIndex);
	// Rebuilds what a change elsewhere in the message made stale: parts whose
	// streaming state changed, and the error.
	void refresh(qsizetype messageIndex);
	void replaceMessage(qsizetype messageIndex, proto::Message message);
	void feedPart(qsizetype messageIndex, qsizetype partIndex, const QString& text);
	void updateAfterPartChange(qsizetype messageIndex, qsizetype partIndex);

	// Replaces `oldCount` rows from `first` by `fresh`, touching only what differs.
	struct DiscardedImages
	{
		QStringList messages{};
		QStringList parts{};
	};
	DiscardedImages reconcileImages(QList<Block>& rows) const;
	void invalidateImages(const DiscardedImages& discarded);
	void replaceRows(qsizetype first, qsizetype oldCount, const QList<Block>& fresh);
	void notifyOpensTurn(qsizetype row);

	// The rows of a message after its parts: the error of an assistant message, or the
	// text and images of a user message; then the meta line.
	static QList<Block> ownBlocks(const MessageNode& node);
	// Brings what depends on the whole list up to date: which messages are stale, the tail error.
	void refreshDerivedState();
	void refreshToolSummary();
	std::optional<quint64> scanLastCompactionSeq() const;
	void refreshContext();
	void refreshTailError();
	const Block& blockAt(qsizetype row) const;
	bool isExpandedByDefault(const Block& block) const;
	bool isExpanded(const Block& block) const;
	void emitRoleChanged(qsizetype row, int role);

	using PartKey = std::pair<QString, qsizetype>; // message id, part index

	QSet<PartKey> m_pacing;
	QList<MessageNode> m_messages;
	QList<Block> m_rows;
	Block m_tailBlock;
	QString m_tailError;
	ToolSummary m_toolSummary;
	bool m_tailShown = false;
	QHash<PartKey, bool> m_expandedOverrides;
	QSet<PartKey> m_shownAll;
	QHash<QString, proto::EditPreview> m_permissionPreviews;
	bool m_reasoningExpanded = false;
	bool m_toolsExpanded = false;
	qsizetype m_windowSize = DefaultWindowSize;
	quint64 m_loadedStart = 0;
	quint64 m_totalMessages = 0;
	std::optional<quint64> m_lastCompactionSeq = std::nullopt;
};

bool messageMatchesToolTarget(const proto::Message& message, QStringView kind, QStringView needle);

} // namespace refgui::session
