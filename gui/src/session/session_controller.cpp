#include "session/session_controller.h"

#include "proto/types.h"
#include "session/preview_image.h"

#include <QPointer>

#include <algorithm>
#include <functional>
#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::session
{
namespace
{

// What a request that outlived its controller reports to whoever still waits for it.
QString destroyedError()
{
	return QStringLiteral("The session was closed.");
}

// The failure to report after an awaited request: the controller is gone or the request failed.
// None when it went through.
template<typename T>
std::optional<SessionController::Result<void>> failureOf(const QPointer<SessionController>& self, const SessionController::Result<T>& result)
{
	if(!self)
	{
		return std::unexpected(destroyedError());
	}
	if(!result)
	{
		return std::unexpected(result.error());
	}
	return std::nullopt;
}

auto readOnlyError()
{
	return client::readOnlyFailure(SessionController::tr("Read-only observer mode."));
}

} // namespace

SessionController::SessionController(client::Backend& backend, QObject* parent)
	: QObject(parent)
	, m_backend(backend)
	, m_model(this)
	, m_feed(m_model, this)
{
	connect(&backend.client(), &client::ServerClient::frameReceived, this, &SessionController::onFrame);
	connect(&backend, &client::Backend::connected, this, [this] {
		if(!m_attached)
		{
			return;
		}
		// A reattach that still waits keeps waiting: without an offer, another front end may have
		// answered it while we were disconnected, and only the live list tells (Workspace).
		if(m_reattachDeferred)
		{
			return;
		}
		// The backend stopped while the session was open and offers to restore it. Attaching now
		// would load it as it is and drop the offer, so Workspace resumes the reattach once the
		// offer was answered.
		m_reattachDeferred = m_backend.isRestoreOffered(m_sessionId);
		if(!m_reattachDeferred)
		{
			reattach();
			return;
		}
		// The run the backend stopped does not go on: its state, queued prompts and questions would
		// only offer buttons the backend cannot answer.
		m_info.status = {};
		m_info.busySince = std::nullopt;
		setInfo(m_info);
		m_model.setPendingPermissions({});
		setQueued({});
		setQuestions({});
	});
	connect(&m_feed, &ConversationFeed::pendingChanged, this, &SessionController::syncTurnState);
	connect(&backend, &client::Backend::stateChanged, this, [this] {
		if(!isConnected())
		{
			m_subscribed = false;
			++m_pageGen;
			++m_attachGen;
			m_inflightAttachGen = 0;
			setLoadingOlder(false);
			setLoadingNewer(false);
		}
		emit connectionChanged();
	});
	connect(&m_model, &ConversationModel::aboutToTrimHead, this, &SessionController::aboutToTrimHead);
	connect(&m_model, &ConversationModel::trimmedHead, this, &SessionController::trimmedHead);
	connect(&m_model, &ConversationModel::aboutToPrependPage, this, &SessionController::aboutToPrependPage);
	connect(&m_model, &ConversationModel::prependedPage, this, &SessionController::prependedPage);
	connect(&m_model, &ConversationModel::messagesEvicted, this, &SessionController::messagesEvicted);
	connect(&m_model, &ConversationModel::previewPartsEvicted, this, &SessionController::previewPartsEvicted);
	connect(&m_model, &ConversationModel::windowChanged, this, [this] {
		syncMoreBefore();
		emit windowChanged();
	});
}

bool SessionController::isConnected() const
{
	return m_backend.state() == client::Backend::State::Connected;
}

bool SessionController::isBusy() const
{
	return m_info.status.state != proto::SessionStatus::State::Idle;
}

bool SessionController::isTurnInProgress() const
{
	return isBusy() || m_feed.hasPending();
}

bool SessionController::isActivelyWorking() const
{
	using State = proto::SessionStatus::State;
	const State state = m_info.status.state;
	const bool activeState = state == State::Busy || state == State::Running || state == State::Compacting;
	return activeState || m_feed.hasPending();
}

QCoro::Task<SessionController::Result<void>> SessionController::create(QString cwd,
                                                                       std::optional<QString> agent,
                                                                       std::optional<proto::ModelRef> model,
                                                                       std::optional<proto::SessionGoal> goal)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	const QPointer<SessionController> self(this); // the controller can be gone when the answer arrives
	const auto created = co_await m_backend.client().createSession(std::move(cwd), std::move(agent), std::move(model), std::move(goal));
	if(const std::optional<Result<void>> failed = failureOf(self, created))
	{
		co_return *failed;
	}
	co_return co_await attach(created->id);
}

QCoro::Task<SessionController::Result<void>> SessionController::attach(QString sessionId,
                                                                       bool foreground,
                                                                       std::optional<proto::GoalUpdate> goal,
                                                                       std::function<bool()> stillCurrent)
{
	if(isReadOnly())
	{
		foreground = false;
	}
	const QPointer<SessionController> self(this); // the controller can be gone when the answer arrives
	// Attaching loads the session as it is, which drops an offer to restore it; the reattach that
	// waited for the answer is gone with it, and the view takes the snapshot as after a reconnect.
	const bool wasDeferred = std::exchange(m_reattachDeferred, false);
	const bool onlyModeChanges = m_subscribed && m_attached && sessionId == m_sessionId && !wasDeferred;
	const int limit = static_cast<int>(m_model.pageSize());
	const quint64 gen = ++m_attachGen;
	m_inflightAttachGen = gen;
	++m_attachingCount;
	const auto snapshot = co_await m_backend.client().attach(sessionId, foreground, limit, std::move(goal));
	if(!self)
	{
		co_return std::unexpected(destroyedError());
	}
	--m_attachingCount;
	if(m_inflightAttachGen == gen)
	{
		m_inflightAttachGen = 0;
	}
	const bool stale = gen != m_attachGen || (stillCurrent && !stillCurrent());
	if(stale)
	{
		if(!snapshot && wasDeferred && m_attached && !m_subscribed)
		{
			m_reattachDeferred = true;
		}
		if(!snapshot)
		{
			co_return std::unexpected(snapshot.error());
		}
		co_return Result<void>();
	}
	if(!snapshot)
	{
		m_reattachDeferred = wasDeferred; // nothing was attached, so the reattach still waits
		co_return std::unexpected(snapshot.error());
	}
	m_foreground = foreground;
	if(onlyModeChanges)
	{
		setInfo(snapshot->info);
		co_return Result<void>();
	}
	// Events that came before the snapshot are in it, or never come, so nothing is
	// buffered. The client resumes us before it handles the next frame.
	m_sessionId = std::move(sessionId);
	m_attached = true;
	adopt(*snapshot);
	co_return Result<void>();
}

QCoro::Task<SessionController::Result<void>> SessionController::detach()
{
	Q_ASSERT(m_attached);
	m_attached = false; // also when the request fails: a lost connection detaches anyway
	++m_pageGen;
	++m_attachGen;
	m_inflightAttachGen = 0;
	m_offWindowMessageIds.clear();
	setLoadingOlder(false);
	setLoadingNewer(false);
	clearCompactionStream();
	m_model.trimToTail(m_model.pageSize());
	co_return co_await m_backend.client().detach(m_sessionId);
}

QCoro::Task<SessionController::Result<void>> SessionController::background()
{
	Q_ASSERT(m_attached);
	m_foreground = false;
	++m_attachGen;
	m_inflightAttachGen = 0;
	co_return co_await m_backend.client().detach(m_sessionId);
}

QCoro::Task<SessionController::Result<void>> SessionController::loadOlder()
{
	Q_ASSERT(hasSession());
	const QString before = m_model.firstMessageId();
	if(!hasMoreBefore() || m_loadingOlder || before.isEmpty())
	{
		co_return Result<void>();
	}
	setLoadingOlder(true);
	const QPointer<SessionController> self(this); // the controller can be gone when the page arrives
	const QString sessionId = m_sessionId;
	const quint64 gen = m_pageGen;
	const auto page = co_await m_backend.client().messages(sessionId, before, static_cast<int>(m_model.pageSize()));
	if(!self)
	{
		co_return std::unexpected(destroyedError());
	}
	// The conversation was replaced while the page was on its way: it does not fit any more.
	const bool stillFits = page && sessionId == m_sessionId && gen == m_pageGen && m_model.firstMessageId() == before;
	if(stillFits)
	{
		if(page->messages.isEmpty())
		{
			setMoreBefore(false);
		}
		else
		{
			const quint64 count = static_cast<quint64>(page->messages.size());
			const quint64 startSeq = (page->startSeq < m_model.loadedStart())
				? page->startSeq
				: (m_model.loadedStart() >= count ? m_model.loadedStart() - count : 0);
			const QStringList evicted = m_model.prependPage(page->messages, startSeq);
			for(const proto::Message& msg : page->messages)
			{
				m_offWindowMessageIds.remove(msg.id);
			}
			for(const QString& evictedId : evicted)
			{
				m_offWindowMessageIds.insert(evictedId);
			}
			if(!hasNewer())
			{
				m_offWindowMessageIds.clear();
			}
			setMoreBefore(page->moreBefore || m_model.loadedStart() > 0);
		}
	}
	setLoadingOlder(false);
	if(!page)
	{
		co_return std::unexpected(page.error());
	}
	co_return Result<void>();
}

QCoro::Task<SessionController::Result<void>> SessionController::loadNewer()
{
	Q_ASSERT(hasSession());
	if(!hasNewer() || m_loadingNewer)
	{
		co_return Result<void>();
	}
	setLoadingNewer(true);
	const QPointer<SessionController> self(this);
	const QString sessionId = m_sessionId;
	const quint64 gen = m_pageGen;
	const quint64 startSeq = m_model.loadedEnd();
	const int limit = static_cast<int>(m_model.pageSize());
	const quint64 endSeq = std::min<quint64>(m_model.totalMessages(), startSeq + static_cast<quint64>(limit));
	const auto page = co_await m_backend.client().messagesRange(sessionId, startSeq, endSeq, limit);
	if(!self)
	{
		co_return std::unexpected(destroyedError());
	}
	const bool stillFits = page && m_attached && sessionId == m_sessionId && gen == m_pageGen && m_model.loadedEnd() == startSeq;
	if(stillFits)
	{
		if(page->messages.isEmpty())
		{
			m_model.clampTotalToLoadedEnd();
			m_offWindowMessageIds.clear();
		}
		else
		{
			m_model.appendPage(page->messages, page->startSeq);
			for(const proto::Message& msg : page->messages)
			{
				m_offWindowMessageIds.remove(msg.id);
			}
			if(!hasNewer())
			{
				m_model.clampTotalToLoadedEnd();
				m_offWindowMessageIds.clear();
			}
		}
	}
	setLoadingNewer(false);
	if(!page)
	{
		co_return std::unexpected(page.error());
	}
	co_return Result<void>();
}

QCoro::Task<SessionController::Result<void>> SessionController::jumpToMessage(int target1Based)
{
	Q_ASSERT(hasSession());
	const quint64 total = m_model.totalMessages();
	if(total == 0)
	{
		co_return Result<void>();
	}
	const int clamped1 = std::clamp<int>(target1Based, 1, static_cast<int>(total));
	const quint64 seq = static_cast<quint64>(clamped1 - 1);
	if(m_model.containsSeq(seq))
	{
		emit jumpScrollRequested(static_cast<int>(seq));
		co_return Result<void>();
	}

	const QPointer<SessionController> self(this);
	const QString sessionId = m_sessionId;
	const quint64 gen = ++m_pageGen;
	setLoadingOlder(false);
	setLoadingNewer(false);

	const qsizetype pageLen = m_model.pageSize();
	const quint64 pageLenU = static_cast<quint64>(pageLen);
	const quint64 half = pageLenU / 2;
	quint64 start = seq > half ? seq - half : 0;
	quint64 end = std::min<quint64>(total, start + pageLenU);
	if(end - start < pageLenU && start > 0)
	{
		start = end > pageLenU ? end - pageLenU : 0;
	}

	const auto page = co_await m_backend.client().messagesRange(sessionId, start, end, static_cast<int>(pageLen));
	if(!self)
	{
		co_return std::unexpected(destroyedError());
	}
	if(!page)
	{
		co_return std::unexpected(page.error());
	}
	if(!m_attached || sessionId != m_sessionId || gen != m_pageGen)
	{
		co_return Result<void>();
	}

	// If byte-capping stopped before reaching `seq`, fetch starting directly from `seq`.
	if(page->messages.isEmpty() || page->startSeq + static_cast<quint64>(page->messages.size()) <= seq)
	{
		const quint64 retryEnd = std::min<quint64>(total, seq + pageLenU);
		const auto retryPage = co_await m_backend.client().messagesRange(sessionId, seq, retryEnd, static_cast<int>(pageLen));
		if(!self)
		{
			co_return std::unexpected(destroyedError());
		}
		if(!retryPage)
		{
			co_return std::unexpected(retryPage.error());
		}
		if(!m_attached || sessionId != m_sessionId || gen != m_pageGen)
		{
			co_return Result<void>();
		}
		m_feed.reset(retryPage->messages, m_model.totalMessages(), retryPage->startSeq, m_model.lastCompactionSeq());
		for(const proto::Message& msg : retryPage->messages)
		{
			m_offWindowMessageIds.remove(msg.id);
		}
		if(!hasNewer())
		{
			m_offWindowMessageIds.clear();
		}
		setMoreBefore(retryPage->moreBefore || retryPage->startSeq > 0);
		emit jumpScrollRequested(static_cast<int>(seq));
		co_return Result<void>();
	}

	m_feed.reset(page->messages, m_model.totalMessages(), page->startSeq, m_model.lastCompactionSeq());
	for(const proto::Message& msg : page->messages)
	{
		m_offWindowMessageIds.remove(msg.id);
	}
	if(!hasNewer())
	{
		m_offWindowMessageIds.clear();
	}
	setMoreBefore(page->moreBefore || page->startSeq > 0);
	emit jumpScrollRequested(static_cast<int>(seq));
	co_return Result<void>();
}

QCoro::Task<SessionController::Result<void>> SessionController::locateAndJump(MessageJumpTarget target)
{
	if(!hasSession())
	{
		co_return Result<void>();
	}
	if(target.seq)
	{
		if(*target.seq >= 0)
		{
			co_return co_await jumpToMessage(*target.seq + 1);
		}
		co_return Result<void>();
	}
	if(!target.messageId.isEmpty())
	{
		if(const std::optional<quint64> seq = m_model.seqOfMessage(target.messageId))
		{
			co_return co_await jumpToMessage(static_cast<int>(*seq) + 1);
		}
		for(const proto::MessageLayoutMeta& meta : std::as_const(m_olderMeta))
		{
			if(meta.id == target.messageId)
			{
				co_return co_await jumpToMessage(static_cast<int>(meta.seq) + 1);
			}
		}
		co_return Result<void>();
	}
	if(target.toolMatchKind.isEmpty() || target.toolMatchNeedle.isEmpty())
	{
		co_return Result<void>();
	}
	if(const std::optional<quint64> seq = m_model.findToolMatchSeq(target.toolMatchKind, target.toolMatchNeedle))
	{
		co_return co_await jumpToMessage(static_cast<int>(*seq) + 1);
	}

	const auto matchesToolKind = [&target](const proto::PartLayoutMeta& part) {
		if(part.kind != u"tool"_s || !part.tool)
		{
			return false;
		}
		if(target.toolMatchKind == u"peer_msg"_s)
		{
			return *part.tool == u"send_message"_s || *part.tool == u"resume_session"_s;
		}
		if(target.toolMatchKind == u"spawn_child"_s)
		{
			return *part.tool == u"create_session"_s;
		}
		return false;
	};
	QList<quint64> candidates;
	for(qsizetype i = m_olderMeta.size() - 1; i >= 0; --i)
	{
		const proto::MessageLayoutMeta& meta = m_olderMeta.at(i);
		if(meta.role == proto::Role::Assistant && !m_model.containsSeq(meta.seq) && std::ranges::any_of(meta.parts, matchesToolKind))
		{
			candidates.append(meta.seq);
		}
	}
	if(candidates.isEmpty())
	{
		co_return Result<void>();
	}
	std::ranges::sort(candidates, std::greater<>{});

	constexpr int MaxProbeRequests = 8;
	const quint64 pageLenU = static_cast<quint64>(std::max<qsizetype>(1, m_model.pageSize()));
	const QPointer<SessionController> self(this);
	const QString sessionId = m_sessionId;
	const quint64 gen = m_pageGen;
	qsizetype cursor = 0;
	bool singleProbeCurrent = false;
	int requests = 0;
	while(cursor < candidates.size() && requests < MaxProbeRequests)
	{
		const quint64 targetSeq = candidates.at(cursor);
		quint64 startSeq = targetSeq;
		if(!singleProbeCurrent)
		{
			const quint64 minStart = targetSeq + 1 > pageLenU ? targetSeq + 1 - pageLenU : 0;
			for(qsizetype j = cursor + 1; j < candidates.size(); ++j)
			{
				if(candidates.at(j) < minStart)
				{
					break;
				}
				startSeq = candidates.at(j);
			}
		}
		const int limit = singleProbeCurrent ? 1 : static_cast<int>(pageLenU);
		++requests;
		const auto page = co_await m_backend.client().messagesRange(sessionId, startSeq, targetSeq + 1, limit);
		if(!self)
		{
			co_return std::unexpected(destroyedError());
		}
		if(!page)
		{
			co_return std::unexpected(page.error());
		}
		if(!m_attached || sessionId != m_sessionId || gen != m_pageGen)
		{
			co_return Result<void>();
		}
		for(qsizetype i = page->messages.size() - 1; i >= 0; --i)
		{
			if(messageMatchesToolTarget(page->messages.at(i), target.toolMatchKind, target.toolMatchNeedle))
			{
				const quint64 matchedSeq = page->startSeq + static_cast<quint64>(i);
				co_return co_await jumpToMessage(static_cast<int>(matchedSeq) + 1);
			}
		}
		if(page->messages.isEmpty())
		{
			singleProbeCurrent = false;
			++cursor;
			continue;
		}
		const quint64 coveredStart = page->startSeq;
		const quint64 coveredEnd = page->startSeq + static_cast<quint64>(page->messages.size());
		if(coveredEnd > targetSeq)
		{
			singleProbeCurrent = false;
			while(cursor < candidates.size() && candidates.at(cursor) >= coveredStart)
			{
				++cursor;
			}
		}
		else
		{
			candidates.erase(std::remove_if(candidates.begin() + cursor + 1, candidates.end(), [coveredStart, coveredEnd](quint64 seq) {
				return seq >= coveredStart && seq < coveredEnd;
			}), candidates.end());
			singleProbeCurrent = true;
		}
	}
	co_return Result<void>();
}

QCoro::Task<SessionController::Result<void>> SessionController::jumpToLatest()
{
	Q_ASSERT(hasSession());
	if(!hasNewer())
	{
		emit jumpScrollRequested(-1);
		co_return Result<void>();
	}

	const QPointer<SessionController> self(this);
	const QString sessionId = m_sessionId;
	const quint64 gen = ++m_pageGen;
	setLoadingOlder(false);
	setLoadingNewer(false);

	const int limit = static_cast<int>(m_model.pageSize());
	const auto snapshot = co_await m_backend.client().attach(sessionId, m_foreground, limit);
	if(!self)
	{
		co_return std::unexpected(destroyedError());
	}
	if(!snapshot)
	{
		co_return std::unexpected(snapshot.error());
	}
	if(!m_attached || sessionId != m_sessionId || gen != m_pageGen)
	{
		co_return Result<void>();
	}
	adopt(*snapshot);
	emit jumpScrollRequested(-1);
	co_return Result<void>();
}

void SessionController::setMessageWindowSize(qsizetype size)
{
	const qsizetype clamped = std::max<qsizetype>(0, size);
	if(m_model.messageWindowSize() == clamped)
	{
		return;
	}
	m_model.setMessageWindowSize(clamped);
	if(!m_attached || m_model.isWindowUnlimited())
	{
		return;
	}
	if(m_following && !hasNewer() && m_model.messageCount() > m_model.maxResident())
	{
		m_model.trimToTail(m_model.maxResident());
	}
}

void SessionController::setFollowing(bool following)
{
	m_following = following;
	if(following && m_attached && !m_model.isWindowUnlimited() && !hasNewer() && m_model.messageCount() > m_model.maxResident())
	{
		m_model.trimToTail(m_model.maxResident());
	}
}

QCoro::Task<SessionController::Result<proto::PromptResult>> SessionController::send(QString text, QList<proto::ImageData> images)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	Q_ASSERT(hasSession());
	m_model.setTailError({}); // a new prompt starts afresh
	co_return co_await whenLive([&] { return m_backend.client().prompt(m_sessionId, std::move(text), std::move(images)); });
}

QCoro::Task<SessionController::Result<void>> SessionController::abort()
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	Q_ASSERT(hasSession());
	co_return co_await m_backend.client().abort(m_sessionId);
}

QCoro::Task<SessionController::Result<proto::RetryNowResult>> SessionController::retryNow()
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	Q_ASSERT(hasSession());
	co_return co_await m_backend.client().retryNow(m_sessionId);
}

QCoro::Task<SessionController::Result<proto::RunToolNowResult>> SessionController::runDelayedTool(QString callId)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	Q_ASSERT(hasSession());
	co_return co_await m_backend.client().runToolNow(m_sessionId, std::move(callId));
}

QCoro::Task<SessionController::Result<proto::RemovedPrompt>> SessionController::undo(std::optional<QString> messageId)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	Q_ASSERT(hasSession());
	co_return co_await whenLive([&] { return m_backend.client().undo(m_sessionId, std::move(messageId)); });
}

QCoro::Task<SessionController::Result<proto::RemovedPrompt>> SessionController::removeQueued(QString messageId)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await whenLive([&] { return m_backend.client().removeQueued(m_sessionId, std::move(messageId)); });
}

QCoro::Task<SessionController::Result<void>> SessionController::runShell(QString command)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await whenLive([&] { return m_backend.client().shell(m_sessionId, std::move(command)); });
}

QCoro::Task<SessionController::Result<QStringList>> SessionController::listFiles(QString query, int limit)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await m_backend.client().listFiles(m_info.cwd, std::move(query), limit);
}

QCoro::Task<SessionController::Result<proto::DirListing>> SessionController::listDirs(QString path, bool includeFiles)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	const std::optional<QString> cwd = m_info.cwd.isEmpty() ? std::nullopt : std::optional<QString>(m_info.cwd);
	co_return co_await m_backend.client().listDirs(std::move(path), cwd, includeFiles);
}

QCoro::Task<SessionController::Result<QStringList>> SessionController::listBinaries(QString query, int limit)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await m_backend.client().listBinaries(std::move(query), limit);
}

QCoro::Task<SessionController::Result<QList<proto::ShellCompletionItem>>> SessionController::completeShell(
	QString line, std::optional<int> cursor, std::optional<int> limit)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await m_backend.client().completeShell(m_info.cwd, std::move(line), cursor, limit);
}

QCoro::Task<SessionController::Result<QString>> SessionController::expandCommand(QString name, QString args)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	co_return co_await m_backend.client().expandCommand(std::move(name), std::move(args), m_info.cwd);
}

QCoro::Task<SessionController::Result<QByteArray>> SessionController::fetchImage(QString imageId)
{
	const bool preview = isPreviewId(imageId);
	if(preview && !previewsReady())
	{
		co_return std::unexpected(client::Failure{u"Unavailable"_s, u"preview_unbound"_s});
	}
	const auto image = co_await m_backend.client().getImage(m_sessionId, std::move(imageId));
	if(!image)
	{
		co_return std::unexpected(image.error());
	}
	if(preview && image->data.size() > (MaxPreviewBytes + 2) / 3 * 4)
	{
		co_return std::unexpected(client::Failure{u"Image too large"_s, u"preview_limit"_s});
	}
	QByteArray::FromBase64Result decoded = QByteArray::fromBase64Encoding(image->data.toLatin1(), QByteArray::AbortOnBase64DecodingErrors);
	if(!decoded)
	{
		co_return std::unexpected(QStringLiteral("invalid image data"));
	}
	if(preview)
	{
		const QByteArray format = previewFormat(decoded.decoded);
		if(decoded.decoded.size() > MaxPreviewBytes || format.isEmpty() || image->mime != u"image/"_s + QString::fromLatin1(format))
		{
			co_return std::unexpected(client::Failure{u"Invalid preview"_s, u"preview_invalid_image"_s});
		}
	}
	co_return std::move(decoded.decoded);
}

QCoro::Task<SessionController::Result<void>> SessionController::permissionReply(QString callId, bool allow, bool always)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	Q_ASSERT(hasSession());
	co_return co_await m_backend.client().permissionReply(m_sessionId, std::move(callId), allow, always);
}

QCoro::Task<SessionController::Result<void>> SessionController::questionReply(QString callId, std::optional<QList<QStringList>> answers)
{
	if(isReadOnly())
	{
		co_return readOnlyError();
	}
	Q_ASSERT(hasSession());
	co_return co_await m_backend.client().questionReply(m_sessionId, std::move(callId), std::move(answers));
}

void SessionController::dropQuestion(const QString& callId)
{
	QList<proto::QuestionRequest> left = m_questions;
	left.removeIf([&](const proto::QuestionRequest& request) { return request.callId == callId; });
	if(left.size() != m_questions.size())
	{
		setQuestions(std::move(left));
	}
}

// The connection is new, so the backend knows nothing of our attachment.
QCoro::Task<SessionController::Result<void>> SessionController::reattach()
{
	const QPointer<SessionController> self(this); // the controller can be gone when the answer arrives
	if(isReadOnly())
	{
		m_foreground = false;
	}
	const int limit = static_cast<int>(m_model.pageSize());
	const quint64 gen = ++m_attachGen;
	m_inflightAttachGen = gen;
	const auto snapshot = co_await m_backend.client().attach(m_sessionId, m_foreground, limit);
	if(!self)
	{
		co_return std::unexpected(destroyedError());
	}
	if(m_inflightAttachGen == gen)
	{
		m_inflightAttachGen = 0;
	}
	if(!m_attached || gen != m_attachGen)
	{
		if(!snapshot)
		{
			co_return std::unexpected(snapshot.error());
		}
		co_return Result<void>();
	}
	if(!snapshot)
	{
		emit reattachFailed(snapshot.error());
		co_return std::unexpected(snapshot.error());
	}
	adopt(*snapshot);
	co_return Result<void>();
}

QCoro::Task<SessionController::Result<void>> SessionController::resumeDeferredReattach()
{
	if(!m_reattachDeferred)
	{
		co_return Result<void>();
	}
	const QPointer<SessionController> self(this); // the controller can be gone when the answer arrives
	m_reattachDeferred = false;
	if(!m_attached)
	{
		co_return Result<void>();
	}
	const Result<void> reattached = co_await reattach();
	if(self && !reattached && m_attached && !m_subscribed)
	{
		m_reattachDeferred = true; // still offered: the offer's end or the view's next request attaches again
	}
	co_return reattached;
}

void SessionController::adopt(const proto::SessionSnapshot& snapshot)
{
	++m_pageGen;
	m_offWindowMessageIds.clear();
	setLoadingOlder(false);
	setLoadingNewer(false);
	clearCompactionStream();
	m_olderMeta = snapshot.layoutMetas;
	m_feed.reset(snapshot.messages, snapshot.totalMessages, snapshot.startSeq, snapshot.lastCompactionSeq);
	m_model.setPendingPermissions(snapshot.pendingPermissions);
	setQueued(snapshot.queued);
	setQuestions(snapshot.pendingQuestions);
	setMoreBefore(snapshot.moreBefore || snapshot.startSeq > 0);
	setInfo(snapshot.info);
	m_subscribed = true;
	emit connectionChanged();
}

void SessionController::onFrame(const proto::ServerFrame& frame)
{
	if(const auto* event = std::get_if<proto::EventFrame>(&frame))
	{
		// Detached, the model is behind; the next attach replaces it.
		if(m_attached && event->sessionId == m_sessionId)
		{
			onEvent(event->event);
		}
	}
}

void SessionController::onEvent(const proto::SessionEvent& event)
{
	if(const auto* info = std::get_if<proto::InfoEvent>(&event))
	{
		setInfo(info->info);
		return;
	}
	if(const auto* queue = std::get_if<proto::QueueEvent>(&event))
	{
		setQueued(queue->messages);
		return;
	}
	if(const auto* question = std::get_if<proto::QuestionEvent>(&event))
	{
		addQuestion(question->request);
		return;
	}
	if(const auto* resolved = std::get_if<proto::QuestionResolvedEvent>(&event))
	{
		dropQuestion(resolved->callId);
		return;
	}
	if(const auto* permission = std::get_if<proto::PermissionEvent>(&event))
	{
		m_model.setPermission(permission->request);
		return;
	}
	if(const auto* resolved = std::get_if<proto::PermissionResolvedEvent>(&event))
	{
		m_model.resolvePermission(resolved->callId);
		return;
	}
	if(const auto* error = std::get_if<proto::ErrorEvent>(&event))
	{
		m_model.setTailError(error->text);
		emit errorReported(error->text);
		return;
	}
	if(const auto* compaction = std::get_if<proto::CompactionStreamEvent>(&event))
	{
		applyCompactionStream(*compaction);
		return;
	}
	if(std::holds_alternative<proto::ClosedEvent>(event))
	{
		clearCompactionStream();
	}
	if(const auto* message = std::get_if<proto::MessageEvent>(&event))
	{
		if(message->message.source.kind == proto::MessageSource::Kind::Compaction && m_info.status.state != proto::SessionStatus::State::Compacting)
		{
			clearCompactionStream();
		}
		if(hasNewer() && !m_model.containsMessage(message->message.id))
		{
			if(!m_offWindowMessageIds.contains(message->message.id))
			{
				m_offWindowMessageIds.insert(message->message.id);
				m_model.noteExternalMessageAdded();
				if(message->message.role == proto::Role::User
				   && message->message.source.kind == proto::MessageSource::Kind::Compaction)
				{
					m_model.noteExternalCompaction();
				}
			}
			return;
		}
		m_offWindowMessageIds.remove(message->message.id);
	}
	if(const auto* part = std::get_if<proto::PartEvent>(&event))
	{
		if(hasNewer() && !m_model.containsMessage(part->messageId))
		{
			return;
		}
	}
	if(const auto* delta = std::get_if<proto::DeltaEvent>(&event))
	{
		if(hasNewer() && !m_model.containsMessage(delta->messageId))
		{
			return;
		}
	}
	if(const auto* removed = std::get_if<proto::RemovedEvent>(&event))
	{
		if(!m_model.containsMessage(removed->messageId))
		{
			const bool tracked = m_offWindowMessageIds.remove(removed->messageId);
			if(tracked || hasNewer())
			{
				m_model.noteExternalMessageRemoved();
			}
			return;
		}
		m_offWindowMessageIds.remove(removed->messageId);
	}
	if(const auto* reset = std::get_if<proto::ResetEvent>(&event))
	{
		++m_pageGen;
		setLoadingOlder(false);
		setLoadingNewer(false);
		m_offWindowMessageIds.clear();
		m_olderMeta = reset->layoutMetas;
		m_feed.apply(event);
		setMoreBefore(reset->moreBefore || reset->startSeq > 0);
		clearCompactionStream();
		return;
	}
	m_feed.apply(event); // ignores permission events: tool parts carry their state
}

void SessionController::addQuestion(const proto::QuestionRequest& request)
{
	const auto known = std::ranges::any_of(m_questions, [&](const proto::QuestionRequest& asked) { return asked.callId == request.callId; });
	if(known)
	{
		return;
	}
	QList<proto::QuestionRequest> questions = m_questions;
	questions.append(request);
	setQuestions(std::move(questions));
}

void SessionController::setQueued(QList<proto::Message> messages)
{
	m_queued = std::move(messages);
	emit queueChanged();
}

void SessionController::setQuestions(QList<proto::QuestionRequest> questions)
{
	m_questions = std::move(questions);
	emit questionsChanged();
}

void SessionController::setMoreBefore(bool moreBefore)
{
	m_moreBefore = moreBefore;
	syncMoreBefore();
}

void SessionController::syncMoreBefore()
{
	const bool now = hasMoreBefore();
	if(now != m_lastMoreBefore)
	{
		m_lastMoreBefore = now;
		emit moreBeforeChanged();
	}
}

void SessionController::syncTurnState()
{
	const bool inProgress = isTurnInProgress();
	if(inProgress != m_lastTurnInProgress)
	{
		m_lastTurnInProgress = inProgress;
		emit turnInProgressChanged();
	}
	const bool working = isActivelyWorking();
	if(working != m_lastActivelyWorking)
	{
		m_lastActivelyWorking = working;
		emit activelyWorkingChanged();
	}
}

void SessionController::setLoadingOlder(bool loading)
{
	if(loading != m_loadingOlder)
	{
		m_loadingOlder = loading;
		emit loadingOlderChanged();
	}
}

void SessionController::setLoadingNewer(bool loading)
{
	if(loading != m_loadingNewer)
	{
		m_loadingNewer = loading;
		emit loadingNewerChanged();
	}
}

void SessionController::setInfo(const proto::SessionInfo& info)
{
	const bool wasBusy = isBusy();
	m_info = info;
	if(m_info.status.state == proto::SessionStatus::State::Idle)
	{
		clearCompactionStream();
	}
	emit infoChanged();
	if(isBusy() != wasBusy)
	{
		emit busyChanged();
	}
	syncTurnState();
}

void SessionController::applyCompactionStream(const proto::CompactionStreamEvent& event)
{
	if(event.done)
	{
		clearCompactionStream();
		return;
	}
	bool changed = !m_compactingActive;
	m_compactingActive = true;
	if(event.reset)
	{
		if(!m_compactingText.isEmpty())
		{
			m_compactingText.clear();
			changed = true;
		}
		if(!m_compactingReasoning.isEmpty())
		{
			m_compactingReasoning.clear();
			changed = true;
		}
		const QString nextModel = event.model.value_or(QString());
		if(m_compactingModel != nextModel)
		{
			m_compactingModel = nextModel;
			changed = true;
		}
		const QString nextNote = event.note.value_or(QString());
		if(m_compactingNote != nextNote)
		{
			m_compactingNote = nextNote;
			changed = true;
		}
	}
	else
	{
		if(event.model && m_compactingModel != *event.model)
		{
			m_compactingModel = *event.model;
			changed = true;
		}
		if(event.note && m_compactingNote != *event.note)
		{
			m_compactingNote = *event.note;
			changed = true;
		}
	}
	if(!event.textDelta.isEmpty())
	{
		m_compactingText.append(event.textDelta);
		changed = true;
	}
	if(!event.reasoningDelta.isEmpty())
	{
		m_compactingReasoning.append(event.reasoningDelta);
		changed = true;
	}
	if(changed)
	{
		emit compactionStreamChanged();
	}
}

void SessionController::clearCompactionStream()
{
	if(!m_compactingActive && m_compactingText.isEmpty() && m_compactingReasoning.isEmpty() && m_compactingModel.isEmpty() && m_compactingNote.isEmpty())
	{
		return;
	}
	m_compactingActive = false;
	m_compactingText.clear();
	m_compactingReasoning.clear();
	m_compactingModel.clear();
	m_compactingNote.clear();
	emit compactionStreamChanged();
}

} // namespace refgui::session
