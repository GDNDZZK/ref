// Adapted from an early version of LightBlueCube/qutie
#include "app/chat_session.h"
#include "app/preview_visibility.h"

#include "composer/shared_history.h"
#include "workspace/session_directory.h"
#include "workspace/session_list_model.h"
#include <QClipboard>
#include <QGuiApplication>
#include <QPointer>
#include <QScopeGuard>
#include <QUuid>
#include <QVariantMap>

#include <atomic>
#include <optional>
#include <utility>

using refgui::client::Backend;
using namespace Qt::StringLiterals;

namespace
{
// What the backend says to an answer for a question that is no longer pending.
const QString NoPendingQuestion = u"No pending question with that id."_s;
// What the backend says to an answer for a permission request that is no longer pending.
const QString NoPendingPermission = u"No pending permission request with that id."_s;
std::atomic_int NextImageGeneration{1};
} // namespace

ChatSession::ChatSession(Backend& backend, const refgui::workspace::BackendConfig& config, QString sessionId, QObject* parent, const refgui::workspace::SessionDirectory* directory)
	: QObject(parent)
	, m_sessionId(std::move(sessionId))
	, m_imageGeneration(NextImageGeneration.fetch_add(1, std::memory_order_relaxed))
	, m_controller(backend)
	, m_composer(config, m_controller, refgui::composer::sharedPromptHistory(), nullptr, directory)
	, m_directory(directory)
{
	connect(&m_controller, &refgui::session::SessionController::connectionChanged, this, [this] {
		if(!m_controller.isConnected())
		{
			m_deferredJumpTarget.reset();
		}
		emit readyChanged();
	});
	connect(&m_controller, &refgui::session::SessionController::turnInProgressChanged, this, &ChatSession::busyChanged);
	connect(&m_controller, &refgui::session::SessionController::activelyWorkingChanged, this, &ChatSession::activelyWorkingChanged);
	connect(&m_controller, &refgui::session::SessionController::infoChanged, this, [this] {
		m_infoOverride.reset();
		emit titleChanged();
		emit infoChanged();
	});
	if(m_directory != nullptr)
	{
		connect(m_directory, &refgui::workspace::SessionDirectory::sessionUpdated, this, [this](const refgui::proto::SessionInfo& info) {
			if(info.id == m_sessionId)
			{
				m_infoOverride = info;
				emit titleChanged();
			}
		});
		connect(m_directory, &refgui::workspace::SessionDirectory::liveChanged, this, [this] {
			if(!m_infoOverride && m_controller.info().id.isEmpty())
			{
				emit titleChanged();
			}
		});
	}
	connect(&m_controller, &refgui::session::SessionController::compactionStreamChanged, this, &ChatSession::compactionStreamChanged);
	connect(&m_controller, &refgui::session::SessionController::moreBeforeChanged, this, &ChatSession::moreBeforeChanged);
	connect(&m_controller, &refgui::session::SessionController::windowChanged, this, &ChatSession::windowChanged);
	connect(&m_controller, &refgui::session::SessionController::loadingOlderChanged, this, &ChatSession::loadingOlderChanged);
	connect(&m_controller, &refgui::session::SessionController::loadingNewerChanged, this, &ChatSession::loadingNewerChanged);
	connect(&m_controller, &refgui::session::SessionController::errorReported, this, &ChatSession::setFailure);
	connect(&m_controller, &refgui::session::SessionController::errorReported, this, &ChatSession::errorReported);
	connect(&m_controller, &refgui::session::SessionController::reattachFailed, this, &ChatSession::setFailure);
	connect(&m_composer, &refgui::composer::ComposerModel::failed, this, &ChatSession::setFailure);
	connect(&m_composer, &refgui::composer::ComposerModel::sent, this, [this] { setFailure({}); });
	connect(&m_composer, &refgui::composer::ComposerModel::interruptRequested, this, &ChatSession::stop);
	connect(this, &ChatSession::draftRestored, &m_composer, &refgui::composer::ComposerModel::restoreDraft);
	connect(&m_controller, &refgui::session::SessionController::aboutToTrimHead, this, &ChatSession::aboutToTrimHead);
	connect(&m_controller, &refgui::session::SessionController::trimmedHead, this, &ChatSession::trimmedHead);
	connect(&m_controller, &refgui::session::SessionController::aboutToPrependPage, this, &ChatSession::aboutToPrependPage);
	connect(&m_controller, &refgui::session::SessionController::prependedPage, this, &ChatSession::prependedPage);
	connect(&m_controller, &refgui::session::SessionController::messagesEvicted, this, [this](const QStringList& messageIds) {
		for(const QString& messageId : messageIds)
		{
			m_messageImageEpochs.remove(messageId);
		}
		emit messagesEvicted(messageIds);
	});
	connect(&m_controller, &refgui::session::SessionController::previewPartsEvicted, this, &ChatSession::previewPartsEvicted);
	connect(&m_controller, &refgui::session::SessionController::jumpScrollRequested, this, [this](int seq) {
		if(m_activeTargetJumpSerial.has_value())
		{
			m_pendingJumpSeq = seq;
			emit pendingJumpSeqChanged();
		}
		emit jumpScrollRequested(seq);
	});
	m_permissionGuard.setSingleShot(true);
	m_permissionGuard.setInterval(PermissionGuard);
	connect(&m_permissionGuard, &QTimer::timeout, this, [this] {
		m_guardPassed = true;
		emit answerChanged();
	});
	connect(&m_controller.model(), &refgui::session::ConversationModel::toolSummaryChanged, this, [this] {
		trackAnswerTarget();
		emit toolsChanged();
	});
	connect(&m_controller, &refgui::session::SessionController::questionsChanged, this, &ChatSession::syncQuestion);
	connect(&m_question, &refgui::session::QuestionPrompt::changed, this, &ChatSession::trackAnswerTarget);
	connect(&m_question, &refgui::session::QuestionPrompt::submitRequested, this,
	        [this](const QString& callId, const QList<QStringList>& answers) { sendQuestionReply(callId, answers); });
	connect(&m_question, &refgui::session::QuestionPrompt::dismissRequested, this,
	        [this](const QString& callId) { sendQuestionReply(callId, std::nullopt); });
}

quint64 ChatSession::messageImageEpoch(const QString& imageId) const
{
	if(imageId.isEmpty())
	{
		return 0;
	}
	const QString messageId = imageId.section(u':', 0, -3);
	if(messageId.isEmpty())
	{
		return 0;
	}
	if(const auto it = m_messageImageEpochs.constFind(messageId); it != m_messageImageEpochs.cend())
	{
		return it.value();
	}
	if(!m_controller.model().containsMessage(messageId))
	{
		return 0;
	}
	const quint64 epoch = m_nextImageEpoch++;
	m_messageImageEpochs.insert(messageId, epoch);
	return epoch;
}

QCoro::Task<refgui::client::Result<void>> ChatSession::attach(bool foreground,
                                                              std::optional<refgui::proto::GoalUpdate> goal,
                                                              std::function<bool()> stillCurrent)
{
	const QPointer<ChatSession> self(this); // the session can be gone when the answer arrives
	auto attachOp = m_controller.attach(m_sessionId, foreground, std::move(goal), stillCurrent);
	const quint64 attachGen = m_controller.attachGeneration();
	const auto result = co_await std::move(attachOp);
	if(!self)
	{
		co_return result;
	}
	if(m_controller.attachGeneration() != attachGen || (stillCurrent && !stillCurrent()))
	{
		co_return result;
	}
	clearPageErrors();
	emit readyChanged();
	if(result && m_controller.isAttached() && m_controller.hasSession())
	{
		if(auto deferred = std::exchange(m_deferredJumpTarget, std::nullopt))
		{
			runJumpToTarget(std::move(*deferred));
		}
	}
	else if(!result)
	{
		m_deferredJumpTarget.reset();
	}
	co_return result;
}

QCoro::Task<refgui::client::Result<QByteArray>> ChatSession::fetchImage(QString imageId)
{
	co_return co_await m_controller.fetchImage(std::move(imageId));
}

QCoro::Task<refgui::client::Result<void>> ChatSession::detach()
{
	const QPointer<ChatSession> self(this); // the session can be gone when the answer arrives
	m_deferredJumpTarget.reset();
	m_activeTargetJumpSerial.reset();
	clearPendingJumpSeq();
	const auto result = co_await m_controller.detach();
	if(!self)
	{
		co_return result;
	}
	emit readyChanged();
	co_return result;
}

QCoro::Task<refgui::client::Result<void>> ChatSession::background()
{
	co_return co_await m_controller.background();
}

QAbstractItemModel* ChatSession::blocks()
{
	return &m_controller.model();
}

bool ChatSession::isBusy() const
{
	return m_controller.isTurnInProgress();
}

bool ChatSession::isActivelyWorking() const
{
	return m_controller.isActivelyWorking();
}

bool ChatSession::isReady() const
{
	return m_controller.isConnected() && m_controller.isAttached();
}

QString ChatSession::statusText() const
{
	return m_failure;
}

const refgui::proto::SessionInfo& ChatSession::effectiveInfo() const
{
	if(m_infoOverride)
	{
		return *m_infoOverride;
	}
	const refgui::proto::SessionInfo& ctrl = m_controller.info();
	if(!ctrl.id.isEmpty())
	{
		return ctrl;
	}
	if(m_directory != nullptr)
	{
		if(const refgui::proto::SessionInfo* known = m_directory->findAny(m_sessionId))
		{
			return *known;
		}
	}
	return ctrl;
}

QString ChatSession::title() const
{
	return effectiveInfo().title;
}

QString ChatSession::displayTitle() const
{
	const QString label = refgui::workspace::SessionListModel::displayTitleFor(effectiveInfo());
	return label.isEmpty() ? m_sessionId : label;
}

QString ChatSession::activity() const
{
	using State = refgui::proto::SessionStatus::State;
	switch(m_controller.info().status.state)
	{
	case State::Idle:
		return u"idle"_s;
	case State::Busy:
		return u"thinking"_s;
	case State::Running:
		return u"running"_s;
	case State::WaitingPermission:
		return u"waiting_permission"_s;
	case State::WaitingQuestion:
		return u"waiting_question"_s;
	case State::Retrying:
		return u"retrying"_s;
	case State::Compacting:
		return u"compacting"_s;
	}
	Q_UNREACHABLE_RETURN(QString());
}

refgui::proto::TodoProgress ChatSession::todoProgress() const
{
	return refgui::proto::todoProgress(m_controller.info().todos);
}

QString ChatSession::todoCurrent() const
{
	const auto current = todoProgress().current;
	return current ? current->content.simplified() : QString(); // on one line, as the terminal UI shows it
}

QString ChatSession::todoCurrentStatus() const
{
	const auto current = todoProgress().current;
	return current ? refgui::proto::todoStatusName(current->status) : QString();
}

QVariantList ChatSession::todoItems() const
{
	QVariantList items;
	for(const refgui::proto::Todo& todo : m_controller.info().todos)
	{
		items.append(QVariantMap{{u"content"_s, todo.content.simplified()}, {u"status"_s, refgui::proto::todoStatusName(todo.status)}});
	}
	return items;
}

QVariantMap ChatSession::todo() const
{
	const refgui::proto::TodoProgress progress = todoProgress();
	return {{u"items"_s, todoItems()}, {u"done"_s, progress.done}, {u"total"_s, progress.total}};
}

qint64 ChatSession::busySince() const
{
	return m_controller.info().busySince.value_or(0);
}

int ChatSession::retryAttempt() const
{
	return static_cast<int>(m_controller.info().status.attempt);
}

qint64 ChatSession::retryAt() const
{
	return m_controller.info().status.nextAt;
}

QString ChatSession::retryError() const
{
	return m_controller.info().status.error;
}

qint64 ChatSession::contextUsed() const
{
	return static_cast<qint64>(m_controller.info().context.used);
}

qint64 ChatSession::contextMax() const
{
	return static_cast<qint64>(m_controller.info().context.max);
}

qint64 ChatSession::contextRecommend() const
{
	return static_cast<qint64>(m_controller.info().context.recommend);
}

qint64 ChatSession::contextAuto() const
{
	return static_cast<qint64>(m_controller.info().context.autoCompact);
}

bool ChatSession::thinkingExpanded() const
{
	return m_controller.model().reasoningExpandedByDefault();
}

bool ChatSession::detailsExpanded() const
{
	return m_controller.model().toolsExpandedByDefault();
}

void ChatSession::toggleReasoning()
{
	m_controller.model().setDefaultExpansion(!thinkingExpanded(), detailsExpanded());
	emit expansionChanged();
}

void ChatSession::toggleDetails()
{
	m_controller.model().setDefaultExpansion(thinkingExpanded(), !detailsExpanded());
	emit expansionChanged();
}

void ChatSession::copyMessage(const QString& messageId)
{
	if(const auto text = m_controller.model().messageText(messageId))
	{
		QGuiApplication::clipboard()->setText(*text);
	}
}

void ChatSession::copyLastReply()
{
	copyMessage(m_controller.model().lastReplyId());
}

void ChatSession::loadOlder()
{
	fetchOlder();
}

void ChatSession::loadNewer()
{
	fetchNewer();
}

void ChatSession::jumpToMessage(int target1Based)
{
	m_deferredJumpTarget.reset();
	runJumpToMessage(target1Based);
}

void ChatSession::jumpToLatest()
{
	m_deferredJumpTarget.reset();
	runJumpToLatest();
}

void ChatSession::clearPendingJumpSeq(int seq)
{
	if(m_pendingJumpSeq == -2)
	{
		return;
	}
	if(seq == -2 || m_pendingJumpSeq == seq)
	{
		m_pendingJumpSeq = -2;
		emit pendingJumpSeqChanged();
	}
}

void ChatSession::jumpToTarget(const QVariantMap& target)
{
	refgui::session::MessageJumpTarget parsed;
	if(target.contains(u"seq"_s))
	{
		const QVariant seqVar = target.value(u"seq"_s);
		const int typeId = seqVar.metaType().id();
		const bool numeric = typeId == QMetaType::Int || typeId == QMetaType::UInt || typeId == QMetaType::LongLong
		                     || typeId == QMetaType::ULongLong || typeId == QMetaType::Double;
		bool ok = false;
		const int seq = seqVar.toInt(&ok);
		if(numeric && ok && seq >= 0)
		{
			parsed.seq = seq;
		}
	}
	parsed.messageId = target.value(u"messageId"_s).toString().trimmed();
	parsed.toolMatchKind = target.value(u"toolMatchKind"_s).toString().trimmed();
	parsed.toolMatchNeedle = target.value(u"toolMatchNeedle"_s).toString().trimmed();
	if(!parsed.seq && parsed.messageId.isEmpty() && (parsed.toolMatchKind.isEmpty() || parsed.toolMatchNeedle.isEmpty()))
	{
		return;
	}
	runJumpToTarget(std::move(parsed));
}

QCoro::Task<> ChatSession::fetchOlder()
{
	const QPointer<ChatSession> self(this); // the session can be gone when the answer arrives
	const auto result = co_await m_controller.loadOlder();
	if(!self)
	{
		co_return;
	}
	const QString error = result ? QString() : result.error().message;
	if(error != m_olderError)
	{
		m_olderError = error;
		emit olderErrorChanged();
	}
}

QCoro::Task<> ChatSession::fetchNewer()
{
	const QPointer<ChatSession> self(this);
	const auto result = co_await m_controller.loadNewer();
	if(!self)
	{
		co_return;
	}
	const QString error = result ? QString() : result.error().message;
	if(error != m_newerError)
	{
		m_newerError = error;
		emit newerErrorChanged();
	}
}

void ChatSession::beginJump()
{
	if(m_jumpInflight++ == 0)
	{
		emit jumpingChanged();
	}
}

void ChatSession::endJump()
{
	if(m_jumpInflight > 0 && --m_jumpInflight == 0)
	{
		emit jumpingChanged();
	}
}

QCoro::Task<> ChatSession::runJumpToMessage(int target1Based)
{
	m_activeTargetJumpSerial.reset();
	clearPendingJumpSeq();
	beginJump();
	const QPointer<ChatSession> self(this);
	const auto guard = qScopeGuard([self] {
		if(self)
		{
			self->endJump();
		}
	});
	setFailure({});
	if(co_await awaitAndReport(m_controller.jumpToMessage(target1Based)))
	{
		clearPageErrors();
	}
}

QCoro::Task<> ChatSession::runJumpToTarget(refgui::session::MessageJumpTarget target)
{
	if(!m_controller.isAttached() || !m_controller.hasSession())
	{
		m_deferredJumpTarget = std::move(target);
		co_return;
	}
	m_deferredJumpTarget.reset();
	clearPendingJumpSeq();
	beginJump();
	const quint64 targetSerial = ++m_targetJumpSerial;
	m_activeTargetJumpSerial = targetSerial;
	const QPointer<ChatSession> self(this);
	const auto guard = qScopeGuard([self, targetSerial] {
		if(self)
		{
			if(self->m_activeTargetJumpSerial == targetSerial)
			{
				self->m_activeTargetJumpSerial.reset();
			}
			self->endJump();
		}
	});
	setFailure({});
	if(co_await awaitAndReport(m_controller.locateAndJump(std::move(target))))
	{
		clearPageErrors();
	}
}

QCoro::Task<> ChatSession::runJumpToLatest()
{
	m_activeTargetJumpSerial.reset();
	clearPendingJumpSeq();
	beginJump();
	const QPointer<ChatSession> self(this);
	const auto guard = qScopeGuard([self] {
		if(self)
		{
			self->endJump();
		}
	});
	setFailure({});
	if(co_await awaitAndReport(m_controller.jumpToLatest()))
	{
		clearPageErrors();
	}
}

void ChatSession::send(const QString& text)
{
	if(m_controller.isReadOnly())
	{
		return;
	}
	Q_ASSERT(!isBusy() && !text.trimmed().isEmpty());
	if(!isReady())
	{
		setFailure(tr("Not connected to the ref backend."));
		return;
	}
	sendPrompt(text);
}

void ChatSession::stop()
{
	if(m_controller.isReadOnly())
	{
		return;
	}
	if(m_controller.isBusy())
	{
		sendAbort();
		return;
	}
	m_controller.showPendingNow(); // the server is done, only the display lags
}

void ChatSession::retryNow()
{
	if(m_controller.isReadOnly() || !isReady())
	{
		return;
	}
	sendRetryNow();
}

bool ChatSession::lastToolDelayed() const
{
	return m_controller.model().toolSummary().lastToolDelayed;
}

int ChatSession::permissionCount() const
{
	return static_cast<int>(m_controller.model().toolSummary().awaitingPermission);
}

// Only questions use the 350ms guard timer; a new question target restarts the guard.
void ChatSession::trackAnswerTarget()
{
	const QString target = m_question.isActive() ? (u"question:"_s + m_question.callId()) : QString();
	if(target != m_guardedTarget)
	{
		m_guardedTarget = target;
		m_guardPassed = false;
		m_permissionGuard.stop();
		if(!target.isEmpty())
		{
			m_permissionGuard.start();
		}
	}
	emit answerChanged();
}

void ChatSession::restartAnswerGuard()
{
	if(m_guardedTarget.isEmpty())
	{
		return;
	}
	m_guardPassed = false;
	m_permissionGuard.start();
	emit answerChanged();
}

void ChatSession::syncQuestion()
{
	const auto& pending = m_controller.pendingQuestions();
	m_question.setRequest(pending.isEmpty() ? std::nullopt : std::optional(pending.first()));
}

void ChatSession::answerOldestPermission(bool allow, bool always)
{
	if(m_question.isActive())
	{
		return;
	}
	const QString& callId = m_controller.model().toolSummary().oldestAwaitingCallId;
	if(callId.isEmpty())
	{
		return;
	}
	permissionReply(callId, allow, always);
}

bool ChatSession::answerKey(int key, const QString& text, int modifiers, bool autoRepeat)
{
	if(m_controller.isReadOnly())
	{
		return false;
	}
	const Qt::KeyboardModifiers held(modifiers);
	if(m_question.isActive())
	{
		if(!answerKeysActive())
		{
			return false;
		}
		if(held.testAnyFlags(Qt::ControlModifier | Qt::AltModifier | Qt::MetaModifier))
		{
			return false; // shortcuts stay shortcuts
		}
		return questionKey(key, text, held, autoRepeat);
	}
	if(permissionCount() > 0)
	{
		return permissionKey(key, held, autoRepeat);
	}
	if(lastToolDelayed())
	{
		const bool isEnter = key == Qt::Key_Return || key == Qt::Key_Enter;
		const bool ctrlOnly = held.testFlag(Qt::ControlModifier) && !held.testAnyFlags(Qt::ShiftModifier | Qt::AltModifier | Qt::MetaModifier);
		if(isEnter && ctrlOnly)
		{
			if(!autoRepeat)
			{
				runDelayedTool(m_controller.model().toolSummary().lastDelayedCallId);
			}
			return true;
		}
	}
	return false;
}

bool ChatSession::isTypedText(const QString& text)
{
	return !text.isEmpty() && text.front().isPrint();
}

bool ChatSession::questionKey(int key, const QString& text, Qt::KeyboardModifiers held, bool autoRepeat)
{
	// A held key moves the highlight, but must not answer, nor answer the next question as well.
	const bool heldKeyDoesNotMove = autoRepeat && key != Qt::Key_Up && key != Qt::Key_Down;
	if(heldKeyDoesNotMove)
	{
		static const QSet<int> cardKeys{Qt::Key_Return, Qt::Key_Enter, Qt::Key_Escape, Qt::Key_Space, Qt::Key_Left,
		                                Qt::Key_Right,  Qt::Key_Tab,   Qt::Key_Backtab};
		const bool isCardKey = cardKeys.contains(key);
		return isCardKey || isTypedText(text);
	}
	if(m_question.handleKey(key, static_cast<int>(held)))
	{
		return true;
	}
	return isTypedText(text);
}

bool ChatSession::permissionKey(int key, Qt::KeyboardModifiers held, bool autoRepeat)
{
	const bool isEnter = key == Qt::Key_Return || key == Qt::Key_Enter;
	const bool hasCtrl = held.testFlag(Qt::ControlModifier) && !held.testAnyFlags(Qt::AltModifier | Qt::MetaModifier);
	if(isEnter && hasCtrl)
	{
		if(!autoRepeat) // a held key must not answer the next request as well
		{
			answerOldestPermission(true, held.testFlag(Qt::ShiftModifier));
		}
		return true;
	}
	const bool plain = !held.testAnyFlags(Qt::ControlModifier | Qt::AltModifier | Qt::MetaModifier | Qt::ShiftModifier);
	if(key == Qt::Key_Escape && plain)
	{
		if(!autoRepeat)
		{
			answerOldestPermission(false, false);
		}
		return true;
	}
	return false;
}

void ChatSession::undo(const QString& messageId)
{
	if(m_controller.isReadOnly())
	{
		return;
	}
	sendUndo(messageId);
}

void ChatSession::undoLast()
{
	if(m_controller.isReadOnly())
	{
		return;
	}
	sendUndo(std::nullopt);
}

QCoro::Task<> ChatSession::sendUndo(std::optional<QString> messageId)
{
	setFailure({});
	const QPointer<ChatSession> self(this); // the session can be gone when the answer arrives
	const auto result = co_await m_controller.undo(std::move(messageId));
	if(!self)
	{
		co_return;
	}
	if(!result)
	{
		setFailure(result.error());
		co_return;
	}
	if(!result->text.isEmpty() || !result->images.isEmpty())
	{
		emit draftRestored(result->text, result->images);
	}
}

void ChatSession::cancelDelayedTool()
{
	stop();
}

void ChatSession::runDelayedTool(const QString& callId)
{
	if(m_controller.isReadOnly() || !isReady())
	{
		return;
	}
	const QString targetCallId = callId.isEmpty() ? m_controller.model().toolSummary().lastDelayedCallId : callId;
	sendRunDelayedTool(targetCallId);
}

void ChatSession::permissionReply(const QString& callId, bool allow, bool always)
{
	if(m_controller.isReadOnly())
	{
		return;
	}
	// The backend's answer takes a moment; a second reply to the same call would be refused.
	if(m_repliedCalls.contains(callId))
	{
		return;
	}
	m_repliedCalls.insert(callId);
	sendPermission(callId, allow, always);
}

template<typename T>
QCoro::Task<bool> ChatSession::awaitAndReport(QCoro::Task<refgui::client::Result<T>> request, std::function<void()> onFailure)
{
	const QPointer<ChatSession> self(this); // the session can be gone when the answer arrives
	const auto result = co_await std::move(request);
	if(!self)
	{
		co_return false;
	}
	if(result)
	{
		co_return true;
	}
	if(onFailure)
	{
		onFailure();
	}
	setFailure(result.error());
	co_return false;
}

QCoro::Task<> ChatSession::sendPrompt(QString text)
{
	setFailure({});
	co_await awaitAndReport(m_controller.send(std::move(text)));
}

QCoro::Task<> ChatSession::sendAbort()
{
	co_await awaitAndReport(m_controller.abort());
}

QCoro::Task<> ChatSession::sendRetryNow()
{
	co_await awaitAndReport(m_controller.retryNow());
}

QCoro::Task<> ChatSession::sendRunDelayedTool(QString callId)
{
	co_await awaitAndReport(m_controller.runDelayedTool(callId));
}

QCoro::Task<> ChatSession::sendPermission(QString callId, bool allow, bool always)
{
	const QPointer<ChatSession> self(this); // the session can be gone when the answer arrives
	const auto result = co_await m_controller.permissionReply(callId, allow, always);
	if(!self || result)
	{
		co_return;
	}
	// remove with protocol 5
	const bool noPending = result.error().code == "no_pending_permission"_L1 || result.error().message == NoPendingPermission;
	if(noPending) // answered elsewhere
	{
		co_return;
	}
	m_repliedCalls.remove(callId);
	setFailure(result.error().message);
}

QCoro::Task<> ChatSession::sendQuestionReply(QString callId, std::optional<QList<QStringList>> answers)
{
	const QPointer<ChatSession> self(this); // the session can be gone when the answer arrives
	const auto result = co_await m_controller.questionReply(callId, std::move(answers));
	if(!self)
	{
		co_return;
	}
	if(result)
	{
		co_return; // the card goes when the backend reports the question resolved
	}
	// remove with protocol 5
	const bool noPending = result.error().code == "no_pending_question"_L1 || result.error().message == NoPendingQuestion;
	if(noPending) // answered elsewhere
	{
		m_controller.dropQuestion(callId);
		co_return;
	}
	if(m_question.isActive() && m_question.callId() == callId)
	{
		m_question.setBusy(false); // the card stays, to be tried again
	}
	setFailure(result.error().message);
}

void ChatSession::clearPageErrors()
{
	if(!m_olderError.isEmpty())
	{
		m_olderError.clear();
		emit olderErrorChanged();
	}
	if(!m_newerError.isEmpty())
	{
		m_newerError.clear();
		emit newerErrorChanged();
	}
}

void ChatSession::setFailure(const QString& text)
{
	m_failure = text;
	emit statusTextChanged();
}


void ChatSession::setFollowing(bool following)
{
	m_controller.setFollowing(following);
}

void ChatSession::setMessageWindowSize(int size)
{
	m_controller.setMessageWindowSize(size);
}

int ChatSession::firstRowForSeq(int seq) const
{
	if(seq < 0)
	{
		return -1;
	}
	return m_controller.model().firstRowForSeq(static_cast<quint64>(seq));
}

int ChatSession::rowCountForSeq(int seq) const
{
	if(seq < 0)
	{
		return 0;
	}
	return m_controller.model().rowCountForSeq(static_cast<quint64>(seq));
}

int ChatSession::seqForRow(int row) const
{
	return m_controller.model().seqForRow(row);
}

// This ticket is local to one lightbox. Neither the cache key nor GetImage carries it.
QString ChatSession::selectPreview(QQuickItem* view, const QString& token)
{
	if(!m_previewViews.contains(view))
	{
		connect(view, &QObject::destroyed, this, [this, view] { m_previewViews.remove(view); });
	}
	auto& selection = m_previewViews[view];
	if(token.isEmpty() || !previewsReady() || previewVisibleRect(view).isEmpty())
	{
		selection = {};
		return {};
	}
	if(selection.token != token)
	{
		selection = {QUuid::createUuid().toString(QUuid::WithoutBraces), token};
	}
	return selection.ticket;
}

bool ChatSession::previewSelected(const QString& ticket, const QString& imageId) const
{
	for(auto it = m_previewViews.cbegin(); it != m_previewViews.cend(); ++it)
	{
		if(it->ticket == ticket && it->token.startsWith(imageId + u':'))
		{
			return it.key()->property("previewToken").toString() == it->token && !previewVisibleRect(it.key()).isEmpty();
		}
	}
	return false;
}

QVariantList ChatSession::allImages() const
{
	return m_controller.model().allImages(previewsReady());
}
