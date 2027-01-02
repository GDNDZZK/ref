#include "app/clipboard.h"
#include "app/smooth_wheel_item.h"
#include "app/line_view_document.h"
#include "app/link_colorizer.h"
#include "app/system_fonts.h"
#include "app/tool_info.h"
#include "icons/icon_provider.h"
#include "math/math_image_provider.h"
#include "mermaid/mermaid_image_provider.h"
#include "session/conversation_model.h"
#include "session_test_data.h"

#include <QClipboard>
#include <QColor>
#include <QCoreApplication>
#include <QFont>
#include <QFontMetricsF>
#include <QGuiApplication>
#include <QJsonArray>
#include <QJsonObject>
#include <QJsonValue>
#include <QPointer>
#include <QQmlComponent>
#include <QQmlContext>
#include <QQmlEngine>
#include <QQuickItem>
#include <QQuickStyle>
#include <QQuickTextDocument>
#include <QQuickWindow>
#include <QRectF>
#include <QSignalSpy>
#include <QTextBlock>
#include <QTextBlockFormat>
#include <QTextCharFormat>
#include <QTextDocument>
#include <QTextFragment>
#include <QTextLayout>
#include <QVariantList>
#include <QVariantMap>
#include <QWheelEvent>
#include <QtTest>
#include <algorithm>
#include <cmath>
#include <functional>
#include <memory>
#include <optional>
#include <utility>

using namespace Qt::StringLiterals;
using refgui::proto::ToolState;
using refgui::session::ConversationModel;

namespace
{

constexpr int WindowWidth = 800;
constexpr int WindowHeight = 600;
constexpr qreal HeaderHeight = 38.0;
constexpr qreal PagePadding = 24.0;
QQuickItem* findLoader(QQuickItem* parent)
{
	for(QQuickItem* child : parent->childItems())
	{
		if(child->metaObject()->className() == QByteArray("QQuickLoader"))
		{
			return child;
		}
	}
	return nullptr;
}

QQuickItem* findChildByName(QQuickItem* root, const QString& name)
{
	if(!root)
		return nullptr;
	if(root->objectName() == name)
		return root;
	for(QQuickItem* child : root->childItems())
	{
		if(QQuickItem* found = findChildByName(child, name))
			return found;
	}
	return nullptr;
}

QQuickItem* findChildTextEdit(QQuickItem* root)
{
	if(!root)
		return nullptr;
	if(QByteArray(root->metaObject()->className()).startsWith("QQuickTextEdit"))
		return root;
	for(QQuickItem* child : root->childItems())
	{
		if(QQuickItem* found = findChildTextEdit(child))
			return found;
	}
	return nullptr;
}

QTextDocument* textDocumentOf(QQuickItem* textEdit)
{
	if(!textEdit)
		return nullptr;
	const auto* wrapper = textEdit->property("textDocument").value<QQuickTextDocument*>();
	return wrapper ? wrapper->textDocument() : nullptr;
}

bool hasNonEmptyLayoutFormats(const QTextDocument* doc)
{
	if(!doc)
		return false;
	for(QTextBlock block = doc->begin(); block.isValid(); block = block.next())
	{
		if(block.layout() && !block.layout()->formats().isEmpty())
			return true;
	}
	return false;
}

QVariantMap makeRow(const QString& number, const QString& sign, const QString& text, const QString& kind)
{
	return {
		{u"number"_s, number},
		{u"sign"_s, sign},
		{u"text"_s, text},
		{u"kind"_s, kind},
	};
}
} // namespace


class StubSession : public QObject
{
	Q_OBJECT
	Q_PROPERTY(int totalMessages READ totalMessages NOTIFY windowChanged)
	Q_PROPERTY(int loadedStart READ loadedStart NOTIFY windowChanged)
	Q_PROPERTY(int loadedEnd READ loadedEnd NOTIFY windowChanged)
	Q_PROPERTY(bool jumping READ isJumping NOTIFY jumpingChanged)

public:
	explicit StubSession(ConversationModel& model, QObject* parent = nullptr)
		: QObject(parent)
		, m_model(model)
	{
		connect(&m_model, &ConversationModel::windowChanged, this, &StubSession::windowChanged);
		connect(&m_model, &ConversationModel::aboutToTrimHead, this, &StubSession::aboutToTrimHead);
		connect(&m_model, &ConversationModel::trimmedHead, this, &StubSession::trimmedHead);
		connect(&m_model, &ConversationModel::aboutToPrependPage, this, &StubSession::aboutToPrependPage);
		connect(&m_model, &ConversationModel::prependedPage, this, &StubSession::prependedPage);
	}

	int totalMessages() const { return static_cast<int>(m_model.totalMessages()); }
	int loadedStart() const { return static_cast<int>(m_model.loadedStart()); }
	int loadedEnd() const { return static_cast<int>(m_model.loadedEnd()); }
	Q_INVOKABLE int seqForRow(int row) const { return m_model.seqForRow(row); }
	Q_INVOKABLE int firstRowForSeq(int seq) const
	{
		return seq < 0 ? -1 : m_model.firstRowForSeq(static_cast<quint64>(seq));
	}
	Q_INVOKABLE int rowCountForSeq(int seq) const
	{
		return seq < 0 ? 0 : m_model.rowCountForSeq(static_cast<quint64>(seq));
	}
	bool isJumping() const { return m_jumping; }
	void setJumping(bool jumping)
	{
		if(m_jumping != jumping)
		{
			m_jumping = jumping;
			emit jumpingChanged();
		}
	}
	Q_INVOKABLE void setFollowing(bool value) { following = value; }
	Q_INVOKABLE void jumpToMessage(int target1Based)
	{
		lastJumpTarget = target1Based;
		if(holdJump)
		{
			setJumping(true);
		}
	}
	Q_INVOKABLE void jumpToLatest()
	{
		jumpToLatestCalled = true;
		if(holdJump)
		{
			setJumping(true);
		}
	}

	bool following = true;
	int lastJumpTarget = 0;
	bool jumpToLatestCalled = false;
	bool holdJump = false;

signals:
	void windowChanged();
	void aboutToTrimHead();
	void trimmedHead(int removedRows);
	void aboutToPrependPage();
	void prependedPage();
	void jumpScrollRequested(int seq);
	void jumpingChanged();

private:
	ConversationModel& m_model;
	bool m_jumping = false;
};

class TestToolBlock : public QObject
{
	Q_OBJECT

private slots:
	void initTestCase();
	void expandsAndCollapsesToolCard();
	void delayedToolBlockShowsDelayButtonsAndEmitsRunNowAndCancel();
	void readOnlyChatViewHidesDelayedAndUndoAndPermissionButtons();
	void shrinkingContentKeepsExactPagePaddingFooter();
	void wheelAccumulatesAndBoostsSpeed();
	void wheelReversalTurnsAroundAtOnce();
	void touchpadCoastInertiaAndBounds();
	void touchpadReverseUpdateStopsCoast();
	void wheelGlideSurvivesContentShift();
	void bottomVisibleSeqTracksViewportAndGaps();
	void trimHeadPreservesMultiBlockRowAnchor();
	void jumpScrollRequestedPositionsTargetSeq();
	void windowedScrubberTracksVisibleSeqAndFreezesDuringTrim();
	void windowedScrubberStaysAnchoredWhileJumpInflight();
	void scrubberIsMonotonicAndConstantSizeWithMixedMessageHeights();
	void smoothScrollerHorizontalAndBoundsPropagation();
	void nestedSmoothScrollerTouchpadDoesNotJumpBackAtBounds();
	void loadOlderDoesNotChainWithoutUserScroll();
	void grepBodyShowsFilterChipsWhileRunningAndWithoutMatches();
	void findBodyShowsQueryBoxAndHorizontallyScrollsLongCriteria();
	void findBodyShowsOutputTextOnErrorAndZeroMatches();
	void bashBodyShowsTimeoutAndCwdBeforeCompletion();
	void genericBodyShowsLiveOutputWhileRunning();
	void mathCardStreamsProgressively();
	void codeCardScrollsWithoutWrapping();
	void mermaidCardStreamsProgressively();
	void lineViewRowsAlign();
	void lineViewCopiesCodeOnly();
	void lineViewHeaderMargin();
	void lineViewDiffSyntax();
	void commandBoxHighlightsBash();
	void outputTextJson();
	void permissionCommandUsesCommandBox();
	void lineViewSanitizesLineSeparators();
	void diffBodyHidesInputAndSuccessOutputButShowsErrorOutput();
	void lineViewTabStopAndContentWidth();
	void svgCardWaitsForFenceAndFallsBack();
	void svgLightboxKeepsBackdropAndRedraws();
};
void TestToolBlock::initTestCase()
{
	QQuickStyle::setStyle(u"Basic"_s);
}

void TestToolBlock::expandsAndCollapsesToolCard()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	ConversationModel model;
	model.reset({
		refgui::test::user(u"u1"_s, u"Run ls"_s),
		refgui::test::assistant(u"a1"_s,
		                        {refgui::test::tool(u"bash"_s, u"List files"_s, ToolState::Done, u"alpha\nbeta\ngamma"_s)}),
	});

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	int toolRow = -1;
	for(int row = 0; row < model.rowCount(); ++row)
	{
		if(model.index(row).data(ConversationModel::KindRole).toString() == u"tool")
		{
			toolRow = row;
			break;
		}
	}
	QVERIFY(toolRow >= 0);

	QQuickItem* toolBlock = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, toolBlock), Q_ARG(int, toolRow));
		return toolBlock != nullptr;
	}());

	const qreal columnWidth = toolBlock->property("columnWidth").toReal();
	QVERIFY(columnWidth > 0);
	QVERIFY(!toolBlock->property("open").toBool());

	// Block.qml places its body inside `column` (the last child of Block).
	const QList<QQuickItem*> blockChildren = toolBlock->childItems();
	QVERIFY(!blockChildren.isEmpty());
	QQuickItem* column = blockChildren.last();
	QVERIFY(!column->childItems().isEmpty());
	QQuickItem* card = column->childItems().first();
	QCOMPARE(card->width(), columnWidth);

	QQuickItem* body = card->findChild<QQuickItem*>(u"toolCardBody"_s);
	QVERIFY(body);
	QQuickItem* bodyLoader = findLoader(body);
	QVERIFY(bodyLoader);

	const qreal collapsedHeight = card->height();
	QCOMPARE(collapsedHeight, HeaderHeight);
	QCOMPARE(body->height(), 0.0);

	// Expanding must grow `body` to `columnWidth` and show ToolBody inside the card.
	QVERIFY(QMetaObject::invokeMethod(toolBlock, "toggleExpanded"));
	QVERIFY(toolBlock->property("open").toBool());

	QQuickItem* toolBody = nullptr;
	QTRY_VERIFY([&] {
		toolBody = bodyLoader->property("item").value<QQuickItem*>();
		return toolBody != nullptr && toolBody->height() > 0 && qFuzzyCompare(body->height(), toolBody->height());
	}());
	QCOMPARE(body->width(), columnWidth);
	QCOMPARE(toolBody->width(), columnWidth);
	QVERIFY(card->height() > collapsedHeight);
	QCOMPARE(card->height(), collapsedHeight + toolBody->height());

	// Collapsing returns the card cleanly to its header height.
	QVERIFY(QMetaObject::invokeMethod(toolBlock, "toggleExpanded"));
	QVERIFY(!toolBlock->property("open").toBool());
	QTRY_COMPARE(body->height(), 0.0);
	QTRY_COMPARE(card->height(), collapsedHeight);

	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::shrinkingContentKeepsExactPagePaddingFooter()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QStringList longLines;
	for(int i = 1; i <= 30; ++i)
	{
		longLines.append(u"Tall streaming reasoning line %1 to exceed a quarter of the viewport height."_s.arg(i));
	}

	ConversationModel model;
	model.reset({
		refgui::test::user(u"u1"_s, u"Explain"_s),
		refgui::test::assistant(u"a1"_s, {refgui::test::reasoning(longLines.join(u'\n'), false)}, false),
	});

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	QVERIFY(!view->property("heldSpace").isValid());
	auto* footer = view->property("footerItem").value<QQuickItem*>();
	QVERIFY(footer);
	QCOMPARE(footer->height(), PagePadding);

	int reasoningRow = -1;
	for(int row = 0; row < model.rowCount(); ++row)
	{
		if(model.index(row).data(ConversationModel::KindRole).toString() == u"reasoning")
		{
			reasoningRow = row;
			break;
		}
	}
	QVERIFY(reasoningRow >= 0);

	QQuickItem* userBlock = nullptr;
	QQuickItem* reasoningBlock = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, userBlock), Q_ARG(int, 0));
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, reasoningBlock), Q_ARG(int, reasoningRow));
		return userBlock != nullptr && reasoningBlock != nullptr && reasoningBlock->height() > WindowHeight * 0.4;
	}());

	// Shrinking while streaming leaves no artificial held space in the footer.
	model.setPart(u"a1"_s, 0, refgui::test::reasoning(u"Short"_s, false));
	QTRY_VERIFY(reasoningBlock->height() < 100.0);
	QCOMPARE(footer->height(), PagePadding);
	QCOMPARE(view->property("naturalEnd").toReal(), footer->y() + PagePadding);

	// Auto-collapsing finished reasoning keeps footer strictly at pagePadding and keeps rows visible.
	model.setPart(u"a1"_s, 0, refgui::test::reasoning(longLines.join(u'\n'), false));
	QTRY_VERIFY(reasoningBlock->height() > 150.0);
	model.setPart(u"a1"_s, 0, refgui::test::reasoning(longLines.join(u'\n'), true));
	QVERIFY(!reasoningBlock->property("expanded").toBool());
	QTRY_VERIFY(reasoningBlock->height() < 60.0);
	QCOMPARE(footer->height(), PagePadding);

	const qreal contentY = view->property("contentY").toReal();
	QVERIFY(userBlock->y() >= contentY - 1.0);
	QVERIFY(reasoningBlock->y() + reasoningBlock->height() > contentY);
	QVERIFY(reasoningBlock->y() + reasoningBlock->height() <= contentY + view->height());

	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::wheelAccumulatesAndBoostsSpeed()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QList<refgui::proto::Message> messages;
	for(int i = 0; i < 20; ++i)
	{
		messages.append(refgui::test::user(u"u%1"_s.arg(i), u"Question %1 with enough text to fill the view."_s.arg(i)));
		messages.append(refgui::test::assistant(u"a%1"_s.arg(i), {refgui::test::text(u"Answer %1\nSecond line\nThird line"_s.arg(i))}));
	}

	ConversationModel model;
	model.reset(messages);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 600.0);
	QTRY_VERIFY(std::abs(view->property("contentY").toReal() - view->property("followTarget").toReal()) < 1.5);
	const qreal startY = std::floor(view->property("maxContentY").toReal()) - 20.0;
	QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, startY), Q_ARG(QVariant, false));
	QCOMPARE(view->property("contentY").toReal(), startY);

	const QPointF localCenter(WindowWidth / 2.0, WindowHeight / 2.0);
	const QPointF globalCenter = window.mapToGlobal(localCenter);
	QWheelEvent firstNotch(localCenter, globalCenter, QPoint(), QPoint(0, 120),
	                       Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &firstNotch);
	QVERIFY(view->property("wheeling").toBool());
	QVERIFY(!view->property("following").toBool());
	const qreal firstTarget = view->property("wheelTarget").toReal();
	QVERIFY(firstTarget < startY);

	// Rapid second notch in the same direction builds boost and accumulates from wheelTarget.
	QWheelEvent secondNotch(localCenter, globalCenter, QPoint(), QPoint(0, 120),
	                        Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &secondNotch);
	const qreal secondTarget = view->property("wheelTarget").toReal();
	const qreal wheelStep = view->property("wheelStep").toReal();
	QVERIFY(view->property("wheelBoost").toReal() > 1.0);
	QVERIFY(startY - secondTarget > 2.0 * wheelStep);

	QTRY_VERIFY(!view->property("wheeling").toBool());
	QVERIFY(std::abs(view->property("contentY").toReal() - secondTarget) < 1.5);

	// Reversing direction resets the boost to 1.0.
	QWheelEvent reverseNotch(localCenter, globalCenter, QPoint(), QPoint(0, -120),
	                         Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &reverseNotch);
	QCOMPARE(view->property("wheelBoost").toReal(), 1.0);

	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::wheelReversalTurnsAroundAtOnce()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QList<refgui::proto::Message> messages;
	for(int i = 0; i < 20; ++i)
	{
		messages.append(refgui::test::user(u"u%1"_s.arg(i), u"Question %1 with enough text to fill the view."_s.arg(i)));
		messages.append(refgui::test::assistant(u"a%1"_s.arg(i), {refgui::test::text(u"Answer %1\nSecond line\nThird line"_s.arg(i))}));
	}

	ConversationModel model;
	model.reset(messages);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 600.0);
	const qreal minY = view->property("minContentY").toReal();
	const qreal maxY = view->property("maxContentY").toReal();
	const qreal midY = std::round((minY + maxY) / 2.0);
	QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, midY), Q_ARG(QVariant, false));
	QCOMPARE(view->property("contentY").toReal(), midY);

	const QPointF localCenter(WindowWidth / 2.0, WindowHeight / 2.0);
	const QPointF globalCenter = window.mapToGlobal(localCenter);
	const auto sendNotch = [&](int angleDeltaY) {
		QWheelEvent ev(localCenter, globalCenter, QPoint(), QPoint(0, angleDeltaY),
		               Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
		QCoreApplication::sendEvent(&window, &ev);
	};

	// A notch up starts the chase; no frame has stepped yet, so the content stands still.
	sendNotch(120);
	QVERIFY(view->property("wheeling").toBool());
	QCOMPARE(view->property("wheelTarget").toReal(), midY - view->property("wheelStep").toReal());

	// A notch down in mid-chase turns the target to the new side of the content at once,
	// instead of adding it to the far-away old target and travelling on the old way.
	sendNotch(-120);
	QVERIFY(view->property("wheeling").toBool());
	QVERIFY(view->property("wheelTarget").toReal() > view->property("contentY").toReal());
	QVERIFY(view->property("wheelTarget").toReal() > midY);
	QCOMPARE(view->property("wheelBoost").toReal(), 1.0); // the reversal reset the boost
	QTRY_VERIFY(view->property("contentY").toReal() > midY);
	QTRY_VERIFY(!view->property("wheeling").toBool());

	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::touchpadCoastInertiaAndBounds()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QList<refgui::proto::Message> messages;
	for(int i = 0; i < 25; ++i)
	{
		messages.append(refgui::test::user(u"u%1"_s.arg(i), u"Prompt %1"_s.arg(i)));
		messages.append(refgui::test::assistant(u"a%1"_s.arg(i), {refgui::test::text(u"Reply %1\nLine two\nLine three"_s.arg(i))}));
	}

	ConversationModel model;
	model.reset(messages);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 800.0);
	const qreal minY = view->property("minContentY").toReal();
	const qreal maxY = view->property("maxContentY").toReal();
	const qreal midY = std::round((minY + maxY) / 2.0);
	QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, midY), Q_ARG(QVariant, false));
	QCOMPARE(view->property("contentY").toReal(), midY);

	const QPointF localCenter(WindowWidth / 2.0, WindowHeight / 2.0);
	const QPointF globalCenter = window.mapToGlobal(localCenter);
	const auto sendPhase = [&](Qt::ScrollPhase phase, const QPoint& pixelDelta, const QPoint& angleDelta = {}) {
		QWheelEvent ev(localCenter, globalCenter, pixelDelta, angleDelta, Qt::NoButton, Qt::NoModifier, phase, false);
		QCoreApplication::sendEvent(&window, &ev);
	};

	// Upward flick (positive pixelDelta.y moves contentY up toward smaller values).
	sendPhase(Qt::ScrollBegin, QPoint());
	QTest::qWait(16);
	sendPhase(Qt::ScrollUpdate, QPoint(0, 36));
	QTest::qWait(16);
	sendPhase(Qt::ScrollUpdate, QPoint(0, 36));
	const qreal yBeforeEnd = view->property("contentY").toReal();
	sendPhase(Qt::ScrollEnd, QPoint());

	QVERIFY(view->property("coasting").toBool());
	QTRY_VERIFY(view->property("contentY").toReal() < yBeforeEnd);
	QTRY_VERIFY(!view->property("coasting").toBool());

	// Native ScrollMomentum cancels synthetic coasting immediately.
	QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, midY), Q_ARG(QVariant, false));
	QCOMPARE(view->property("contentY").toReal(), midY);
	sendPhase(Qt::ScrollBegin, QPoint());
	QTest::qWait(16);
	sendPhase(Qt::ScrollUpdate, QPoint(0, 36));
	QTest::qWait(16);
	sendPhase(Qt::ScrollUpdate, QPoint(0, 36));
	sendPhase(Qt::ScrollEnd, QPoint());
	QVERIFY(view->property("coasting").toBool());
	sendPhase(Qt::ScrollMomentum, QPoint(0, 8));
	QVERIFY(!view->property("coasting").toBool());

	// Mouse wheel cancels synthetic coasting immediately.
	QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, midY), Q_ARG(QVariant, false));
	QCOMPARE(view->property("contentY").toReal(), midY);
	sendPhase(Qt::ScrollBegin, QPoint());
	QTest::qWait(16);
	sendPhase(Qt::ScrollUpdate, QPoint(0, 36));
	QTest::qWait(16);
	sendPhase(Qt::ScrollUpdate, QPoint(0, 36));
	sendPhase(Qt::ScrollEnd, QPoint());
	QVERIFY(view->property("coasting").toBool());
	sendPhase(Qt::NoScrollPhase, QPoint(), QPoint(0, 120));
	QVERIFY(!view->property("coasting").toBool());

	// At top boundary, upward flick must not start coasting.
	QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, minY), Q_ARG(QVariant, false));
	QCOMPARE(view->property("contentY").toReal(), minY);
	sendPhase(Qt::ScrollBegin, QPoint());
	QTest::qWait(16);
	sendPhase(Qt::ScrollUpdate, QPoint(0, 40));
	sendPhase(Qt::ScrollEnd, QPoint());
	QVERIFY(!view->property("coasting").toBool());
	QCOMPARE(view->property("contentY").toReal(), minY);

	// Downward flick reaching maxContentY stops coasting and re-engages following.
	QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, maxY - 120.0), Q_ARG(QVariant, false));
	QVERIFY(!view->property("following").toBool());
	sendPhase(Qt::ScrollBegin, QPoint());
	QTest::qWait(16);
	sendPhase(Qt::ScrollUpdate, QPoint(0, -50));
	QTest::qWait(16);
	sendPhase(Qt::ScrollUpdate, QPoint(0, -50));
	sendPhase(Qt::ScrollEnd, QPoint());
	QTRY_VERIFY(!view->property("coasting").toBool());
	QTRY_VERIFY(view->property("following").toBool());
	QTRY_VERIFY(std::abs(view->property("contentY").toReal() - view->property("maxContentY").toReal()) < 1.5);

	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::touchpadReverseUpdateStopsCoast()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QList<refgui::proto::Message> messages;
	for(int i = 0; i < 25; ++i)
	{
		messages.append(refgui::test::user(u"u%1"_s.arg(i), u"Prompt %1"_s.arg(i)));
		messages.append(refgui::test::assistant(u"a%1"_s.arg(i), {refgui::test::text(u"Reply %1\nLine two\nLine three"_s.arg(i))}));
	}

	ConversationModel model;
	model.reset(messages);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 800.0);
	const qreal minY = view->property("minContentY").toReal();
	const qreal maxY = view->property("maxContentY").toReal();
	const qreal midY = std::round((minY + maxY) / 2.0);
	QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, midY), Q_ARG(QVariant, false));
	QCOMPARE(view->property("contentY").toReal(), midY);

	const QPointF localCenter(WindowWidth / 2.0, WindowHeight / 2.0);
	const QPointF globalCenter = window.mapToGlobal(localCenter);
	const auto sendPhase = [&](Qt::ScrollPhase phase, const QPoint& pixelDelta) {
		QWheelEvent ev(localCenter, globalCenter, pixelDelta, QPoint(), Qt::NoButton, Qt::NoModifier, phase, false);
		QCoreApplication::sendEvent(&window, &ev);
	};

	// Upward flick starts the synthetic coast.
	sendPhase(Qt::ScrollBegin, QPoint());
	QTest::qWait(16);
	sendPhase(Qt::ScrollUpdate, QPoint(0, 36));
	QTest::qWait(16);
	sendPhase(Qt::ScrollUpdate, QPoint(0, 36));
	sendPhase(Qt::ScrollEnd, QPoint());
	QVERIFY(view->property("coasting").toBool());
	QVERIFY(view->property("coastVelocity").toReal() < 0.0);

	// A downward update, with no ScrollBegin ahead of it (a platform that skips Begin),
	// stops the coast at once instead of letting it move against the fingers.
	sendPhase(Qt::ScrollUpdate, QPoint(0, -36));
	QVERIFY(!view->property("coasting").toBool());
	QCOMPARE(view->property("coastVelocity").toReal(), 0.0);

	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::wheelGlideSurvivesContentShift()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QList<refgui::proto::Message> messages;
	for(int i = 0; i < 30; ++i)
	{
		messages.append(refgui::test::user(u"u%1"_s.arg(i), u"Question %1 with enough text to fill the view."_s.arg(i)));
		messages.append(refgui::test::assistant(u"a%1"_s.arg(i), {refgui::test::text(u"Answer %1\nSecond line\nThird line"_s.arg(i))}));
	}

	ConversationModel model;
	model.reset(messages);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 1200.0);
	const qreal minY = view->property("minContentY").toReal();
	const qreal maxY = view->property("maxContentY").toReal();
	const qreal startY = std::floor(minY + (maxY - minY) * 0.75);
	QVERIFY(QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, startY), Q_ARG(QVariant, false)));
	QCOMPARE(view->property("contentY").toReal(), startY);

	const QPointF localCenter(WindowWidth / 2.0, WindowHeight / 2.0);
	const QPointF globalCenter = window.mapToGlobal(localCenter);
	for(int i = 0; i < 3; ++i)
	{
		QWheelEvent ev(localCenter, globalCenter, QPoint(), QPoint(0, 120),
		               Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
		QCoreApplication::sendEvent(&window, &ev);
	}
	QTest::qWait(20);
	QVERIFY(view->property("wheeling").toBool());
	const qreal remainingBeforeShift = view->property("wheelRemaining").toReal();
	QVERIFY(remainingBeforeShift < -50.0);

	// Simulate ListView originY/delegate-recycling shifting contentY past the old absolute target.
	const qreal shiftedY = view->property("contentY").toReal() - 200.0;
	QVERIFY(shiftedY > minY + 100.0);
	view->setProperty("contentY", shiftedY);
	const qreal targetAfterShift = view->property("wheelTarget").toReal();
	QVERIFY(targetAfterShift < shiftedY);
	QVERIFY(std::abs(targetAfterShift - (shiftedY + remainingBeforeShift)) < 2.0);

	QTRY_VERIFY(!view->property("wheeling").toBool());
	const qreal finalY = view->property("contentY").toReal();
	QVERIFY(finalY < shiftedY);
	QVERIFY(std::abs(finalY - targetAfterShift) < 2.0);

	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::bottomVisibleSeqTracksViewportAndGaps()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QList<refgui::proto::Message> messages;
	for(int i = 0; i < 20; ++i)
	{
		messages.append(refgui::test::user(u"u%1"_s.arg(i), u"Prompt %1"_s.arg(i)));
		messages.append(refgui::test::assistant(u"a%1"_s.arg(i), {refgui::test::text(u"Reply %1\nSecond line"_s.arg(i))}));
	}
	const int total = static_cast<int>(messages.size());

	ConversationModel model;
	model.reset(messages);
	StubSession stub(model);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));
	view->setProperty("session", QVariant::fromValue<QObject*>(&stub));

	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 600.0);
	QTRY_COMPARE(view->property("bottomVisibleSeq").toInt(), total);

	const qreal minY = view->property("minContentY").toReal();
	QVERIFY(QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, minY), Q_ARG(QVariant, false)));
	QTRY_VERIFY(view->property("bottomVisibleSeq").toInt() > 0 && view->property("bottomVisibleSeq").toInt() < total);

	view->setProperty("session", QVariant::fromValue<QObject*>(nullptr));
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::trimHeadPreservesMultiBlockRowAnchor()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	constexpr int TotalMessages = 28;
	QList<refgui::proto::Message> messages;
	messages.reserve(TotalMessages);
	for(int i = 0; i < TotalMessages; ++i)
	{
		const QString id = u"m_%1"_s.arg(i);
		if(i % 2 == 0)
		{
			messages.append(refgui::test::user(id, u"Prompt %1"_s.arg(i)));
		}
		else
		{
			messages.append(refgui::test::assistant(
				id,
				{refgui::test::reasoning(u"Reasoning %1"_s.arg(i)),
				 refgui::test::text(u"Body %1.\n\n```cpp\nint v = %1;\nint w = v + 1;\n```\n\nDone."_s.arg(i))}));
		}
	}

	ConversationModel model;
	model.setMessageWindowSize(10);
	model.reset(messages);
	StubSession stub(model);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));
	view->setProperty("session", QVariant::fromValue<QObject*>(&stub));

	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 800.0);
	constexpr int AnchorSeq = 19;
	constexpr int RowOffset = 2;
	const int anchorRowBefore = model.firstRowForSeq(AnchorSeq) + RowOffset;
	QCOMPARE(model.index(anchorRowBefore).data(ConversationModel::KindRole).toString(), u"code"_s);

	view->setProperty("following", false);
	QVERIFY(QMetaObject::invokeMethod(view, "positionViewAtIndex", Q_ARG(int, anchorRowBefore), Q_ARG(int, 0)));
	QQuickItem* anchorItemBefore = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, anchorItemBefore), Q_ARG(int, anchorRowBefore));
		return anchorItemBefore != nullptr && anchorItemBefore->height() > 20.0;
	}());
	constexpr qreal IntraOffset = 10.0;
	const qreal yBefore = anchorItemBefore->y() + IntraOffset;
	QVERIFY(QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, yBefore), Q_ARG(QVariant, false)));
	QVERIFY(!view->property("following").toBool());
	QVERIFY(std::abs(view->property("contentY").toReal() - yBefore) < 1.5);

	const QStringList evicted = model.trimToTail(12);
	QVERIFY(!evicted.isEmpty());
	QTRY_VERIFY(!view->property("trimmingWindow").toBool());

	const int anchorRowAfter = model.firstRowForSeq(AnchorSeq) + RowOffset;
	QVERIFY(anchorRowAfter < anchorRowBefore);
	QQuickItem* anchorItemAfter = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, anchorItemAfter), Q_ARG(int, anchorRowAfter));
		return anchorItemAfter != nullptr;
	}());
	const qreal actualY = view->property("contentY").toReal();
	QVERIFY(std::abs(actualY - (anchorItemAfter->y() + IntraOffset)) < 1.5);
	QVariant topRowVar;
	QVERIFY(QMetaObject::invokeMethod(view, "rowNearY", Q_RETURN_ARG(QVariant, topRowVar), Q_ARG(QVariant, actualY + 2.0), Q_ARG(QVariant, 1)));
	QCOMPARE(topRowVar.toInt(), anchorRowAfter);

	view->setProperty("session", QVariant::fromValue<QObject*>(nullptr));
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::jumpScrollRequestedPositionsTargetSeq()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QList<refgui::proto::Message> messages;
	for(int i = 0; i < 30; ++i)
	{
		messages.append(refgui::test::user(u"u%1"_s.arg(i), u"Prompt %1"_s.arg(i)));
		messages.append(refgui::test::assistant(u"a%1"_s.arg(i), {refgui::test::text(u"Reply %1\nLine two\nLine three"_s.arg(i))}));
	}

	ConversationModel model;
	model.reset(messages);
	StubSession stub(model);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));
	view->setProperty("session", QVariant::fromValue<QObject*>(&stub));

	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 600.0);
	QTRY_VERIFY(view->property("following").toBool());

	emit stub.jumpScrollRequested(10);
	QTRY_VERIFY(!view->property("following").toBool());
	QTRY_VERIFY(view->property("contentY").toReal() < view->property("maxContentY").toReal() - 200.0);
	const int targetRow = model.firstRowForSeq(10);
	QQuickItem* targetItem = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, targetItem), Q_ARG(int, targetRow));
		return targetItem != nullptr;
	}());
	const qreal cy = view->property("contentY").toReal();
	QVERIFY(targetItem->y() + targetItem->height() >= cy);
	QVERIFY(targetItem->y() <= cy + view->height());

	view->setProperty("session", QVariant::fromValue<QObject*>(nullptr));
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::windowedScrubberTracksVisibleSeqAndFreezesDuringTrim()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	constexpr int TotalMessages = 28;
	QList<refgui::proto::Message> messages;
	messages.reserve(TotalMessages);
	for(int i = 0; i < TotalMessages; ++i)
	{
		const QString id = u"m_%1"_s.arg(i);
		if(i % 2 == 0)
		{
			messages.append(refgui::test::user(id, u"Prompt %1"_s.arg(i)));
		}
		else
		{
			messages.append(refgui::test::assistant(
				id,
				{refgui::test::reasoning(u"Reasoning %1"_s.arg(i)),
				 refgui::test::text(u"Body %1.\n\n```cpp\nint v = %1;\nint w = v + 1;\n```\n\nDone."_s.arg(i))}));
		}
	}

	ConversationModel model;
	model.setMessageWindowSize(10);
	model.reset(messages);
	QVERIFY(model.trimToTail(20).size() == 8);
	StubSession stub(model);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("moreBefore", true);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));
	view->setProperty("session", QVariant::fromValue<QObject*>(&stub));

	QQuickItem* scrollBar = nullptr;
	for(QQuickItem* child : view->childItems())
	{
		if(child->objectName() == u"chatScrollBar"_s)
		{
			scrollBar = child;
			break;
		}
	}
	QVERIFY(scrollBar);

	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 800.0);
	QTRY_VERIFY(view->property("following").toBool());
	QTRY_VERIFY(qAbs(scrollBar->property("displayFraction").toReal() - 1.0) < 0.001);
	QTRY_VERIFY(!scrollBar->property("frozen").toBool());
	const qreal nominalHeight = scrollBar->property("nominalMessageHeight").toReal();
	const qreal expectedTailSize = std::clamp(std::max(1.0, view->height() / nominalHeight) / qreal(TotalMessages), 0.04, 0.85);
	QTRY_VERIFY(std::abs(scrollBar->property("sizeRatio").toReal() - expectedTailSize) < 0.001);

	constexpr int AnchorSeq = 20;
	const int anchorRow = model.firstRowForSeq(AnchorSeq);
	QVERIFY(anchorRow >= 0);
	view->setProperty("following", false);
	QVERIFY(QMetaObject::invokeMethod(view, "positionViewAtIndex", Q_ARG(int, anchorRow), Q_ARG(int, 0)));
	QQuickItem* anchorItem = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, anchorItem), Q_ARG(int, anchorRow));
		return anchorItem != nullptr && anchorItem->height() > 10.0;
	}());
	QVERIFY(QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, anchorItem->y() + 10.0), Q_ARG(QVariant, false)));
	QTRY_VERIFY(!view->property("following").toBool());
	QTRY_VERIFY(!scrollBar->property("frozen").toBool());

	const int bottomSeq = view->property("bottomVisibleSeq").toInt();
	const qreal scrollProgress = view->property("scrollProgress").toReal();
	QVERIFY(bottomSeq > 8 && bottomSeq < TotalMessages);
	QVERIFY(scrollProgress > 0.0 && scrollProgress < 1.0);
	const qreal preTrimFraction = scrollBar->property("displayFraction").toReal();
	const qreal preTrimSizeRatio = scrollBar->property("sizeRatio").toReal();
	QVERIFY(std::abs(preTrimFraction - scrollProgress) < 0.001);

	// Trimming head freezes the scrubber until anchor restoration settles.
	const QStringList evicted = model.trimToTail(12);
	QVERIFY(!evicted.isEmpty());
	QVERIFY(view->property("trimmingWindow").toBool());
	QVERIFY(scrollBar->property("frozen").toBool());
	QVERIFY(std::abs(scrollBar->property("displayFraction").toReal() - preTrimFraction) < 0.0001);
	QVERIFY(std::abs(scrollBar->property("sizeRatio").toReal() - preTrimSizeRatio) < 0.0001);

	QTRY_VERIFY(!view->property("trimmingWindow").toBool());
	QTRY_VERIFY(!scrollBar->property("frozen").toBool());
	QVERIFY(std::abs(scrollBar->property("displayFraction").toReal() - preTrimFraction) < 0.01);
	QVERIFY(std::abs(scrollBar->property("sizeRatio").toReal() - preTrimSizeRatio) < 0.0001);

	// Clearing the session resets settled scrubber values.
	view->setProperty("moreBefore", false);
	view->setProperty("session", QVariant::fromValue<QObject*>(nullptr));
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
	QCOMPARE(view->property("bottomVisibleSeq").toInt(), 0);
	QCOMPARE(view->property("scrollProgress").toReal(), 0.0);
	QTRY_VERIFY(std::abs(scrollBar->property("displayFraction").toReal()) < 0.001);
	QTRY_VERIFY(std::abs(scrollBar->property("sizeRatio").toReal() - 1.0) < 0.001);
}

void TestToolBlock::windowedScrubberStaysAnchoredWhileJumpInflight()
{
	QQmlEngine engine;
	QSignalSpy warningSpy(&engine, &QQmlEngine::warnings);
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	constexpr int TotalMessages = 40;
	QList<refgui::proto::Message> messages;
	messages.reserve(TotalMessages);
	for(int i = 0; i < TotalMessages; ++i)
	{
		const QString id = u"m_%1"_s.arg(i);
		if(i % 2 == 0)
		{
			messages.append(refgui::test::user(id, u"Prompt %1"_s.arg(i)));
		}
		else
		{
			messages.append(refgui::test::assistant(
				id,
				{refgui::test::reasoning(u"Reasoning %1"_s.arg(i)),
				 refgui::test::text(u"Body %1.\n\n```cpp\nint v = %1;\nint w = v + 1;\n```\n\nDone."_s.arg(i))}));
		}
	}

	ConversationModel model;
	model.setMessageWindowSize(10);
	model.reset(messages);
	QCOMPARE(model.trimToTail(20).size(), 20);
	StubSession stub(model);
	stub.holdJump = true;

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));
	window.requestActivate();
	QTRY_VERIFY(window.isActive());

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("moreBefore", true);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));
	view->setProperty("session", QVariant::fromValue<QObject*>(&stub));

	QQuickItem* scrollBar = nullptr;
	for(QQuickItem* child : view->childItems())
	{
		if(child->objectName() == u"chatScrollBar"_s)
		{
			scrollBar = child;
			break;
		}
	}
	QVERIFY(scrollBar);

	QQuickItem* handle = nullptr;
	for(QQuickItem* child : scrollBar->childItems())
	{
		if(QByteArray(child->metaObject()->className()).startsWith("ScrollHandle"))
		{
			handle = child;
			break;
		}
	}
	QVERIFY(handle);

	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 800.0);
	QTRY_VERIFY(view->property("following").toBool());
	QTRY_VERIFY(handle->height() > 2.0 && scrollBar->height() > 50.0);
	QTRY_VERIFY(qAbs(scrollBar->property("displayFraction").toReal() - 1.0) < 0.001);
	QTRY_VERIFY(!scrollBar->property("frozen").toBool());

	const QPoint handleCenter = handle->mapToScene(QPointF(handle->width() / 2.0, handle->height() / 2.0)).toPoint();
	const QPoint barTarget = scrollBar->mapToScene(QPointF(scrollBar->width() / 2.0, handle->height() / 2.0 + 80.0)).toPoint();
	QTest::mouseMove(&window, handleCenter);
	QTest::mousePress(&window, Qt::LeftButton, Qt::NoModifier, handleCenter);
	QTRY_VERIFY(scrollBar->property("pressed").toBool());
	QTest::mouseMove(&window, barTarget);
	QTRY_VERIFY(scrollBar->property("dragFraction").toReal() < 0.25);
	const qreal releaseDragFraction = scrollBar->property("dragFraction").toReal();
	const int expectedTarget = scrollBar->property("scrubTargetSeq").toInt();
	QVERIFY(expectedTarget >= 1 && expectedTarget < 15);

	QTest::mouseRelease(&window, Qt::LeftButton, Qt::NoModifier, barTarget);
	QCOMPARE(stub.lastJumpTarget, expectedTarget);
	QVERIFY(stub.isJumping());
	QVERIFY(!scrollBar->property("pressed").toBool());
	QVERIFY(scrollBar->property("frozen").toBool());
	QVERIFY(std::abs(scrollBar->property("displayFraction").toReal() - releaseDragFraction) < 0.0001);
	QVERIFY(std::abs(scrollBar->property("activeFraction").toReal() - releaseDragFraction) < 0.0001);

	// While the remote jump is in flight, the thumb stays anchored at the release fraction without bouncing back.
	QTest::qWait(50);
	QVERIFY(scrollBar->property("frozen").toBool());
	QVERIFY(std::abs(scrollBar->property("displayFraction").toReal() - releaseDragFraction) < 0.0001);
	QVERIFY(std::abs(scrollBar->property("activeFraction").toReal() - releaseDragFraction) < 0.0001);

	// Complete the jump: load the target window, request jump scroll, and clear jumping.
	view->setProperty("hasNewer", true);
	view->setProperty("moreBefore", false);
	model.reset(messages.mid(0, 16), TotalMessages, 0);
	emit stub.jumpScrollRequested(expectedTarget - 1);
	stub.setJumping(false);
	QVERIFY(scrollBar->property("frozen").toBool()); // pendingJumpSeq keeps it frozen until view positions
	QTRY_VERIFY(!scrollBar->property("frozen").toBool());
	QVERIFY(!view->property("following").toBool());
	QVERIFY(view->property("bottomVisibleSeq").toInt() >= expectedTarget && view->property("bottomVisibleSeq").toInt() <= 16);
	const qreal settledFrac = scrollBar->property("displayFraction").toReal();
	QVERIFY(settledFrac > 0.0 && settledFrac < 0.35);
	QVERIFY(std::abs(scrollBar->property("activeFraction").toReal() - settledFrac) < 0.0001);
	QVERIFY(std::abs(settledFrac - scrollBar->property("rawDisplayFraction").toReal()) < 0.001);
	QVERIFY2(warningSpy.isEmpty(), "Scrubber release jump test emitted QML warnings");

	view->setProperty("session", QVariant::fromValue<QObject*>(nullptr));
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::scrubberIsMonotonicAndConstantSizeWithMixedMessageHeights()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	constexpr int TotalMessages = 30;
	QList<refgui::proto::Message> messages;
	messages.reserve(TotalMessages);
	for(int i = 0; i < TotalMessages; ++i)
	{
		const QString id = u"mix_%1"_s.arg(i);
		if(i % 2 == 0)
		{
			messages.append(refgui::test::user(id, u"Short %1"_s.arg(i)));
		}
		else
		{
			messages.append(refgui::test::assistant(
				id,
				{refgui::test::reasoning(u"Thought %1\nLine two\nLine three"_s.arg(i)),
				 refgui::test::text(u"Body %1.\n\n```cpp\nint a = %1;\nint b = a * 2;\nint c = b + 3;\n```\n\nEnd."_s.arg(i))}));
		}
	}

	ConversationModel model;
	model.reset(messages);
	StubSession stub(model);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));
	view->setProperty("session", QVariant::fromValue<QObject*>(&stub));

	QQuickItem* scrollBar = nullptr;
	for(QQuickItem* child : view->childItems())
	{
		if(child->objectName() == u"chatScrollBar"_s)
		{
			scrollBar = child;
			break;
		}
	}
	QVERIFY(scrollBar);

	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 1000.0);
	const qreal nominalHeight = scrollBar->property("nominalMessageHeight").toReal();
	const qreal expectedSizeRatio = std::clamp(std::max(1.0, view->height() / nominalHeight) / qreal(TotalMessages), 0.04, 0.85);
	QTRY_VERIFY(std::abs(scrollBar->property("sizeRatio").toReal() - expectedSizeRatio) < 0.001);
	const qreal initialThumbHeight = scrollBar->property("thumbHeight").toReal();

	const qreal minY = view->property("minContentY").toReal();
	const qreal maxY = view->property("maxContentY").toReal();
	QVERIFY(QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, minY), Q_ARG(QVariant, false)));
	QTRY_VERIFY(std::abs(scrollBar->property("displayFraction").toReal()) < 0.001);

	qreal prevFraction = 0.0;
	constexpr int Steps = 24;
	for(int s = 1; s <= Steps; ++s)
	{
		const qreal y = minY + (maxY - minY) * (qreal(s) / qreal(Steps));
		QVERIFY(QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, y), Q_ARG(QVariant, false)));
		QCoreApplication::processEvents();
		const qreal frac = scrollBar->property("displayFraction").toReal();
		const qreal ratio = scrollBar->property("sizeRatio").toReal();
		const qreal thumbH = scrollBar->property("thumbHeight").toReal();
		QVERIFY(frac >= prevFraction - 0.0001);
		QVERIFY(std::abs(ratio - expectedSizeRatio) < 0.0001);
		QVERIFY(std::abs(thumbH - initialThumbHeight) < 0.01);
		prevFraction = frac;
	}
	const qreal finalMaxY = view->property("maxContentY").toReal();
	QVERIFY(QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, finalMaxY), Q_ARG(QVariant, false)));
	QCoreApplication::processEvents();
	QVERIFY(scrollBar->property("displayFraction").toReal() >= prevFraction - 0.0001);
	QTRY_VERIFY(std::abs(scrollBar->property("displayFraction").toReal() - 1.0) < 0.001);

	view->setProperty("session", QVariant::fromValue<QObject*>(nullptr));
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::smoothScrollerHorizontalAndBoundsPropagation()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	const QByteArray qml = R"QML(
import QtQuick
import RefGui
Item {
	width: 400
	height: 400
	Flickable {
		id: outerFlick
		objectName: "outerFlick"
		anchors.fill: parent
		contentWidth: width
		contentHeight: 1600
		boundsBehavior: Flickable.StopAtBounds
		SmoothScroller {
			id: outerScroller
			objectName: "outerScroller"
			target: outerFlick
		}
		Item {
			y: 200
			width: 400
			height: 200
			Flickable {
				id: innerFlick
				objectName: "innerFlick"
				anchors.fill: parent
				contentWidth: width
				contentHeight: 600
				boundsBehavior: Flickable.StopAtBounds
				SmoothScroller {
					id: innerScroller
					objectName: "innerScroller"
					target: innerFlick
					propagateAtBounds: true
				}
			}
		}
	}
}
)QML";
	QQmlComponent component(&engine);
	component.setData(qml, QUrl(u"qrc:/qt/qml/RefGui/SmoothScrollerTest.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(400, 400);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* root = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(root);
	root->setParentItem(window.contentItem());

	auto* outerFlick = root->findChild<QQuickItem*>(u"outerFlick"_s);
	auto* innerFlick = root->findChild<QQuickItem*>(u"innerFlick"_s);
	auto* outerScroller = root->findChild<QObject*>(u"outerScroller"_s);
	auto* innerScroller = root->findChild<QObject*>(u"innerScroller"_s);
	QVERIFY(outerFlick && innerFlick && outerScroller && innerScroller);

	const QMetaObject* scrollerMeta = outerScroller->metaObject();
	QVERIFY(!scrollerMeta->property(scrollerMeta->indexOfProperty("wheeling")).isWritable());
	QVERIFY(!scrollerMeta->property(scrollerMeta->indexOfProperty("coasting")).isWritable());

	outerFlick->setProperty("contentY", 200.0);
	innerFlick->setProperty("contentY", 100.0);
	const QPointF innerLocal(200.0, 100.0);
	const QPointF innerGlobal = window.mapToGlobal(innerLocal);

	// Horizontal-only wheel event must be ignored by both vertical SmoothScrollers.
	QWheelEvent horizEv(innerLocal, innerGlobal, QPoint(), QPoint(120, 0),
	                    Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &horizEv);
	QVERIFY(!innerScroller->property("wheeling").toBool());
	QVERIFY(!outerScroller->property("wheeling").toBool());

	// Vertical wheel inside innerFlick scrolls innerFlick without moving outerFlick.
	QWheelEvent innerDown(innerLocal, innerGlobal, QPoint(), QPoint(0, -120),
	                    Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &innerDown);
	QVERIFY(innerScroller->property("wheeling").toBool());
	QVERIFY(!outerScroller->property("wheeling").toBool());
	QTRY_VERIFY(!innerScroller->property("wheeling").toBool());
	QCOMPARE(outerFlick->property("contentY").toReal(), 200.0);

	// At innerFlick's top bound, upward wheel propagates to outerFlick.
	innerFlick->setProperty("contentY", 0.0);
	QWheelEvent propagateUp(innerLocal, innerGlobal, QPoint(), QPoint(0, 120),
	                      Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &propagateUp);
	QVERIFY(!innerScroller->property("wheeling").toBool());
	QVERIFY(outerScroller->property("wheeling").toBool());
	QTRY_VERIFY(!outerScroller->property("wheeling").toBool());
	QVERIFY(outerFlick->property("contentY").toReal() < 200.0);
}

void TestToolBlock::nestedSmoothScrollerTouchpadDoesNotJumpBackAtBounds()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	QSignalSpy warningsSpy(&engine, &QQmlEngine::warnings);

	const QByteArray qml = R"QML(
import QtQuick
import RefGui
Item {
	width: 400
	height: 400
	Flickable {
		id: outerFlick
		objectName: "outerFlick"
		anchors.fill: parent
		contentWidth: width
		contentHeight: 1600
		boundsBehavior: Flickable.StopAtBounds
		SmoothScroller {
			id: outerScroller
			objectName: "outerScroller"
			target: outerFlick
		}
		Item {
			y: 400
			width: 400
			height: 200
			Flickable {
				id: innerFlick
				objectName: "innerFlick"
				anchors.fill: parent
				contentWidth: width
				contentHeight: 400
				boundsBehavior: Flickable.StopAtBounds
				SmoothScroller {
					id: innerScroller
					objectName: "innerScroller"
					target: innerFlick
					propagateAtBounds: true
				}
			}
		}
	}
}
)QML";
	QQmlComponent component(&engine);
	component.setData(qml, QUrl(u"qrc:/qt/qml/RefGui/NestedTouchpadBoundsTest.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(400, 400);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* root = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(root);
	root->setParentItem(window.contentItem());

	auto* outerFlick = root->findChild<QQuickItem*>(u"outerFlick"_s);
	auto* innerFlick = root->findChild<QQuickItem*>(u"innerFlick"_s);
	auto* innerScroller = root->findChild<QObject*>(u"innerScroller"_s);
	QVERIFY(outerFlick && innerFlick && innerScroller);
	QVERIFY(!innerScroller->property("allowTargetHorizontalWheel").toBool());

	const auto sendPhase = [&](Qt::ScrollPhase phase, const QPoint& pixelDelta) {
		const QPointF innerCenter = innerFlick->mapToScene(QPointF(innerFlick->width() / 2.0, innerFlick->height() / 2.0));
		QVERIFY(innerCenter.y() >= 0.0 && innerCenter.y() < window.height());
		QWheelEvent ev(innerCenter, window.mapToGlobal(innerCenter), pixelDelta, pixelDelta * 2,
		               Qt::NoButton, Qt::NoModifier, phase, false);
		QCoreApplication::sendEvent(&window, &ev);
	};

	// a) Fast downward touchpad gesture with initial horizontal tremor stays pinned at maxContentY.
	constexpr qreal startOuterY = 300.0;
	constexpr qreal maxInnerY = 200.0;
	outerFlick->setProperty("contentY", startOuterY);
	innerFlick->setProperty("contentY", 0.0);
	qreal prevInnerY = 0.0;
	bool reachedBottom = false;
	const auto checkDownStep = [&] {
		const qreal y = innerFlick->property("contentY").toReal();
		QVERIFY2(y >= prevInnerY - 0.01, qPrintable(u"innerFlick jumped back: %1 -> %2"_s.arg(prevInnerY).arg(y)));
		if(reachedBottom)
		{
			QVERIFY2(std::abs(y - maxInnerY) <= 0.5, qPrintable(u"innerFlick left bottom bound: %1"_s.arg(y)));
		}
		else if(y >= maxInnerY - 0.5)
		{
			reachedBottom = true;
		}
		prevInnerY = y;
	};

	sendPhase(Qt::ScrollBegin, QPoint(1, 0));
	checkDownStep();
	if(QTest::currentTestFailed()) return;
	for(int i = 0; i < 4; ++i)
	{
		QTest::qWait(8);
		sendPhase(Qt::ScrollUpdate, QPoint(0, -60));
		checkDownStep();
		if(QTest::currentTestFailed()) return;
	}
	QVERIFY(reachedBottom);
	sendPhase(Qt::ScrollUpdate, QPoint(0, -30));
	checkDownStep();
	if(QTest::currentTestFailed()) return;
	sendPhase(Qt::ScrollUpdate, QPoint(1, -30));
	checkDownStep();
	if(QTest::currentTestFailed()) return;
	sendPhase(Qt::ScrollMomentum, QPoint(0, -25));
	checkDownStep();
	if(QTest::currentTestFailed()) return;
	sendPhase(Qt::ScrollEnd, QPoint(0, 0));
	checkDownStep();
	if(QTest::currentTestFailed()) return;
	QTest::qWait(50);
	checkDownStep();
	if(QTest::currentTestFailed()) return;
	QVERIFY2(outerFlick->property("contentY").toReal() > startOuterY,
	         qPrintable(u"outerFlick did not scroll down: %1"_s.arg(outerFlick->property("contentY").toReal())));

	// b) Fast upward touchpad gesture with initial horizontal tremor stays pinned at 0.
	outerFlick->setProperty("contentY", startOuterY);
	innerFlick->setProperty("contentY", maxInnerY);
	prevInnerY = maxInnerY;
	bool reachedTop = false;
	const auto checkUpStep = [&] {
		const qreal y = innerFlick->property("contentY").toReal();
		QVERIFY2(y <= prevInnerY + 0.01, qPrintable(u"innerFlick jumped forward: %1 -> %2"_s.arg(prevInnerY).arg(y)));
		if(reachedTop)
		{
			QVERIFY2(std::abs(y) <= 0.5, qPrintable(u"innerFlick left top bound: %1"_s.arg(y)));
		}
		else if(y <= 0.5)
		{
			reachedTop = true;
		}
		prevInnerY = y;
	};

	sendPhase(Qt::ScrollBegin, QPoint(-1, 0));
	checkUpStep();
	if(QTest::currentTestFailed()) return;
	for(int i = 0; i < 4; ++i)
	{
		QTest::qWait(8);
		sendPhase(Qt::ScrollUpdate, QPoint(0, 60));
		checkUpStep();
		if(QTest::currentTestFailed()) return;
	}
	QVERIFY(reachedTop);
	sendPhase(Qt::ScrollUpdate, QPoint(0, 30));
	checkUpStep();
	if(QTest::currentTestFailed()) return;
	sendPhase(Qt::ScrollUpdate, QPoint(-1, 30));
	checkUpStep();
	if(QTest::currentTestFailed()) return;
	sendPhase(Qt::ScrollMomentum, QPoint(0, 25));
	checkUpStep();
	if(QTest::currentTestFailed()) return;
	sendPhase(Qt::ScrollEnd, QPoint(0, 0));
	checkUpStep();
	if(QTest::currentTestFailed()) return;
	QTest::qWait(50);
	checkUpStep();
	if(QTest::currentTestFailed()) return;
	QVERIFY2(outerFlick->property("contentY").toReal() < startOuterY,
	         qPrintable(u"outerFlick did not scroll up: %1"_s.arg(outerFlick->property("contentY").toReal())));

	// c) Pure horizontal wheel still scrolls a horizontally-scrollable Flickable with SmoothScroller.
	const QByteArray horizQml = R"QML(
import QtQuick
import RefGui
Item {
	width: 400
	height: 200
	Flickable {
		id: horizFlick
		objectName: "horizFlick"
		anchors.fill: parent
		contentWidth: 800
		contentHeight: 600
		boundsBehavior: Flickable.StopAtBounds
		SmoothScroller {
			id: horizScroller
			objectName: "horizScroller"
			target: horizFlick
		}
	}
}
)QML";
	QQmlComponent horizComponent(&engine);
	horizComponent.setData(horizQml, QUrl(u"qrc:/qt/qml/RefGui/HorizontalScrollerTest.qml"_s));
	QVERIFY2(horizComponent.isReady(), qPrintable(horizComponent.errorString()));

	std::unique_ptr<QObject> horizCreated(horizComponent.create());
	QVERIFY2(horizCreated, qPrintable(horizComponent.errorString()));
	auto* horizRoot = qobject_cast<QQuickItem*>(horizCreated.get());
	QVERIFY(horizRoot);
	horizRoot->setParentItem(window.contentItem());

	auto* horizFlick = horizRoot->findChild<QQuickItem*>(u"horizFlick"_s);
	auto* horizScroller = horizRoot->findChild<QObject*>(u"horizScroller"_s);
	QVERIFY(horizFlick && horizScroller);
	QVERIFY(horizScroller->property("allowTargetHorizontalWheel").toBool());
	QCOMPARE(horizFlick->property("contentX").toReal(), 0.0);

	const QPointF horizCenter = horizFlick->mapToScene(QPointF(horizFlick->width() / 2.0, horizFlick->height() / 2.0));
	QWheelEvent horizWheel(horizCenter, window.mapToGlobal(horizCenter), QPoint(), QPoint(-120, 0),
	                       Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &horizWheel);
	QTRY_VERIFY2(horizFlick->property("contentX").toReal() > 0.0,
	             qPrintable(u"horizFlick did not scroll horizontally: %1"_s.arg(horizFlick->property("contentX").toReal())));

	// d) No QML warnings.
	QVERIFY2(warningsSpy.isEmpty(), qPrintable(u"Unexpected QML warnings: %1"_s.arg(warningsSpy.count())));
}
void TestToolBlock::loadOlderDoesNotChainWithoutUserScroll()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QList<refgui::proto::Message> initial;
	for(int i = 20; i < 40; ++i)
	{
		initial.append(refgui::test::user(u"u%1"_s.arg(i), u"Prompt %1"_s.arg(i)));
		initial.append(refgui::test::assistant(u"a%1"_s.arg(i), {refgui::test::text(u"Reply %1\nLine two"_s.arg(i))}));
	}
	ConversationModel model;
	model.reset(initial, 80, 40);
	StubSession stub(model);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("moreBefore", true);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));
	view->setProperty("session", QVariant::fromValue<QObject*>(&stub));

	QSignalSpy olderSpy(view, SIGNAL(loadOlderRequested()));
	QTRY_VERIFY(view->property("maxContentY").toReal() > view->property("minContentY").toReal() + 600.0);
	QTRY_VERIFY(!view->property("pendingJumpToEnd").toBool());
	auto scrollToSettledTop = [&] {
		QVERIFY(QMetaObject::invokeMethod(view, "positionViewAtBeginning"));
		QVERIFY(QMetaObject::invokeMethod(view, "forceLayout"));
		QCoreApplication::processEvents();
		for(int attempt = 0; attempt < 4; ++attempt)
		{
			const qreal minY = view->property("minContentY").toReal();
			QVERIFY(QMetaObject::invokeMethod(view, "scrollTo", Q_ARG(QVariant, minY), Q_ARG(QVariant, false)));
			QCoreApplication::processEvents();
			if(std::abs(view->property("contentY").toReal() - view->property("minContentY").toReal()) <= 0.5)
			{
				break;
			}
		}
		QVERIFY2(std::abs(view->property("contentY").toReal() - view->property("minContentY").toReal()) <= 1.0,
		         qPrintable(u"contentY=%1 minContentY=%2"_s.arg(view->property("contentY").toReal())
		                        .arg(view->property("minContentY").toReal())));
	};
	scrollToSettledTop();
	if(QTest::currentTestFailed())
	{
		return;
	}
	QCOMPARE(olderSpy.count(), 0);

	const QPointF localCenter(WindowWidth / 2.0, WindowHeight / 2.0);
	const QPointF globalCenter = window.mapToGlobal(localCenter);
	QWheelEvent upAtTop(localCenter, globalCenter, QPoint(), QPoint(0, 120),
	                    Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &upAtTop);
	QTRY_COMPARE(olderSpy.count(), 1);
	QTRY_VERIFY(!view->property("wheeling").toBool());

	// Simulate SessionController::loadOlder() completing: prependPage + synchronous loadingOlder=false.
	view->setProperty("loadingOlder", true);
	QList<refgui::proto::Message> olderPage;
	olderPage.append(refgui::test::user(u"u19"_s, u"Short older prompt"_s));
	model.prependPage(olderPage, 39);
	view->setProperty("loadingOlder", false);
	QTest::qWait(120);
	QCOMPARE(olderSpy.count(), 1);
	QTRY_VERIFY(!view->property("settlingPrepend").toBool());
	QCOMPARE(olderSpy.count(), 1);

	// A deliberate upward wheel notch at the top boundary requests the next older page.
	scrollToSettledTop();
	if(QTest::currentTestFailed())
	{
		return;
	}
	QCOMPARE(olderSpy.count(), 1);
	QWheelEvent upAgain(localCenter, globalCenter, QPoint(), QPoint(0, 120),
	                    Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &upAgain);
	QTRY_COMPARE(olderSpy.count(), 2);
	view->setProperty("session", QVariant::fromValue<QObject*>(nullptr));
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::delayedToolBlockShowsDelayButtonsAndEmitsRunNowAndCancel()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	ConversationModel model;
	model.reset({
		refgui::test::user(u"u1"_s, u"Run sleep"_s),
		refgui::test::assistant(u"a1"_s, {refgui::test::tool(u"bash"_s, u"Sleep briefly"_s, ToolState::Delayed)}, false),
	});

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));
	window.requestActivate();
	QTRY_VERIFY(window.isActive());

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	int toolRow = -1;
	for(int row = 0; row < model.rowCount(); ++row)
	{
		if(model.index(row).data(ConversationModel::KindRole).toString() == u"tool"_s)
		{
			toolRow = row;
			break;
		}
	}
	QVERIFY(toolRow >= 0);

	QQuickItem* toolBlock = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, toolBlock), Q_ARG(int, toolRow));
		return toolBlock != nullptr;
	}());
	QVERIFY(!toolBlock->property("open").toBool()); // delaySection opens without expanding ToolBody

	const auto findByName = [](QQuickItem* root, const QString& name) -> QQuickItem* {
		const std::function<QQuickItem*(QQuickItem*)> walk = [&](QQuickItem* item) -> QQuickItem* {
			if(!item)
				return nullptr;
			if(item->objectName() == name)
				return item;
			for(QQuickItem* child : item->childItems())
			{
				if(QQuickItem* found = walk(child))
					return found;
			}
			return nullptr;
		};
		return walk(root);
	};
	QQuickItem* runNowBtn = nullptr;
	QQuickItem* cancelBtn = nullptr;
	QTRY_VERIFY([&] {
		runNowBtn = findByName(toolBlock, u"toolDelayRunNowButton"_s);
		cancelBtn = findByName(toolBlock, u"toolDelayCancelButton"_s);
		return runNowBtn != nullptr && cancelBtn != nullptr && runNowBtn->isVisible() && cancelBtn->isVisible();
	}());

	QSignalSpy runNowSpy(view, SIGNAL(runNowRequested(QString)));
	QSignalSpy cancelSpy(view, SIGNAL(cancelRequested()));
	const QPoint runNowPt = runNowBtn->mapToScene(QPointF(runNowBtn->width() / 2.0, runNowBtn->height() / 2.0)).toPoint();
	QTest::mouseClick(&window, Qt::LeftButton, Qt::NoModifier, runNowPt);
	QTRY_COMPARE(runNowSpy.size(), 1);
	QCOMPARE(runNowSpy.first().first().toString(), u"call-bash"_s);

	const QPoint cancelPt = cancelBtn->mapToScene(QPointF(cancelBtn->width() / 2.0, cancelBtn->height() / 2.0)).toPoint();
	QTest::mouseClick(&window, Qt::LeftButton, Qt::NoModifier, cancelPt);
	QTRY_COMPARE(cancelSpy.size(), 1);

	model.setPart(u"a1"_s, 0, refgui::test::tool(u"bash"_s, u"Sleep briefly"_s, ToolState::Done, u"ok"_s));
	QTRY_VERIFY(!runNowBtn->isVisible());
	QTRY_VERIFY(!cancelBtn->isVisible());
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}
void TestToolBlock::grepBodyShowsFilterChipsWhileRunningAndWithoutMatches()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	const auto grepPart = [](ToolState state, const QJsonObject& input, const std::optional<QString>& output, const QJsonValue& meta) {
		return refgui::proto::ToolPart{
			.callId = u"call-grep"_s,
			.name = u"grep"_s,
			.purpose = u"Search symbol"_s,
			.input = input,
			.state = state,
			.output = output,
			.meta = meta,
			.time = refgui::test::StartTime,
		};
	};
	const QJsonObject initialInput{
		{u"pattern"_s, u"foo("_s},
		{u"path"_s, u"gui/src/app"_s},
		{u"glob"_s, u"*.qml"_s},
		{u"literal"_s, true},
		{u"ignore_case"_s, true},
		{u"context"_s, 2},
		{u"limit"_s, 50},
	};

	ConversationModel model;
	model.reset({
		refgui::test::user(u"u1"_s, u"Find foo("_s),
		refgui::test::assistant(u"a1"_s, {grepPart(ToolState::Running, initialInput, std::nullopt, {})}, false),
	});

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	int toolRow = -1;
	for(int row = 0; row < model.rowCount(); ++row)
	{
		if(model.index(row).data(ConversationModel::KindRole).toString() == u"tool"_s)
		{
			toolRow = row;
			break;
		}
	}
	QVERIFY(toolRow >= 0);

	QQuickItem* toolBlock = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, toolBlock), Q_ARG(int, toolRow));
		return toolBlock != nullptr;
	}());
	QVERIFY(QMetaObject::invokeMethod(toolBlock, "toggleExpanded"));
	QVERIFY(toolBlock->property("open").toBool());

	const auto findByName = [](QQuickItem* root, const QString& name) -> QQuickItem* {
		const std::function<QQuickItem*(QQuickItem*)> walk = [&](QQuickItem* item) -> QQuickItem* {
			if(!item)
				return nullptr;
			if(item->objectName() == name)
				return item;
			for(QQuickItem* child : item->childItems())
			{
				if(QQuickItem* found = walk(child))
					return found;
			}
			return nullptr;
		};
		return walk(root);
	};

	QQuickItem* queryBox = nullptr;
	QTRY_VERIFY([&] {
		queryBox = findByName(toolBlock, u"grepQueryBox"_s);
		return queryBox != nullptr && queryBox->isVisible();
	}());
	QTRY_VERIFY(toolBlock->height() >= HeaderHeight + queryBox->height() && !toolBlock->property("folding").toBool());

	QQuickItem* patternText = findByName(queryBox, u"queryPatternText"_s);
	QVERIFY(patternText != nullptr && patternText->isVisible());
	QCOMPARE(patternText->property("text").toString(), u"foo("_s);
	QCOMPARE(patternText->property("truncated").toBool(), false);

	const auto filterKey = [&](const QString& objName) -> QString {
		QQuickItem* item = findByName(queryBox, objName);
		return (item && item->isVisible()) ? item->property("keyText").toString() : QString();
	};
	const auto filterValue = [&](const QString& objName) -> QString {
		QQuickItem* item = findByName(queryBox, objName);
		return (item && item->isVisible()) ? item->property("valueText").toString() : QString();
	};
	const auto filterLabel = [&](const QString& objName) -> QString {
		QQuickItem* item = findByName(queryBox, objName);
		return (item && item->isVisible()) ? item->property("labelText").toString() : QString();
	};
	QTRY_COMPARE(filterKey(u"grepPathFilter"_s), u"path"_s);
	QCOMPARE(filterValue(u"grepPathFilter"_s), u"gui/src/app"_s);
	QCOMPARE(filterKey(u"grepGlobFilter"_s), u"files"_s);
	QCOMPARE(filterValue(u"grepGlobFilter"_s), u"*.qml"_s);
	QCOMPARE(filterLabel(u"grepLiteralFilter"_s), u"literal"_s);
	QCOMPARE(filterLabel(u"grepIgnoreCaseFilter"_s), u"ignore case"_s);
	QCOMPARE(filterKey(u"grepContextFilter"_s), u"context"_s);
	QCOMPARE(filterValue(u"grepContextFilter"_s), u"2"_s);
	QCOMPARE(filterKey(u"grepLimitFilter"_s), u"limit"_s);
	QCOMPARE(filterValue(u"grepLimitFilter"_s), u"50"_s);

	model.setPart(u"a1"_s, 0, grepPart(ToolState::Done, initialInput, u"No matches found."_s, QJsonObject{{u"matches"_s, 0}, {u"files"_s, 0}}));
	QTRY_VERIFY(queryBox->isVisible());
	QCOMPARE(patternText->property("text").toString(), u"foo("_s);

	// Long pattern and long path stay untruncated and scroll horizontally.
	const QString longPattern = u"(?:veryLongRegexIdentifierAlpha|veryLongRegexIdentifierBeta|veryLongRegexIdentifierGamma|veryLongRegexIdentifierDelta)_suffix[0-9]+"_s;
	const QString longPath = u"/home/example/very/deeply/nested/workspace/packages/core/src/components/search/submodules"_s;
	model.setPart(u"a1"_s, 0, grepPart(ToolState::Done, QJsonObject{
		{u"pattern"_s, longPattern},
		{u"path"_s, longPath},
		{u"limit"_s, 0},
	}, u"No matches found."_s, QJsonObject{{u"matches"_s, 0}, {u"files"_s, 0}}));
	QTRY_COMPARE(patternText->property("text").toString(), longPattern);
	QCOMPARE(patternText->property("truncated").toBool(), false);
	QTRY_COMPARE(filterValue(u"grepPathFilter"_s), longPath);
	QTRY_VERIFY(findByName(queryBox, u"grepLimitFilter"_s) == nullptr);
	QQuickItem* flick = findByName(queryBox, u"queryBoxFlick"_s);
	QVERIFY(flick);
	QTRY_VERIFY(flick->width() > 0.0 && flick->height() > 0.0 && flick->property("contentWidth").toReal() > flick->width());
	QVERIFY(flick->property("interactive").toBool());
	QCOMPARE(flick->property("contentX").toReal(), 0.0);
	QTRY_VERIFY(!toolBlock->property("folding").toBool() && !toolBlock->property("easing").toBool());

	QQuickItem* copyBtn = findByName(queryBox, u"queryCopyButton"_s);
	QVERIFY(copyBtn != nullptr);
	QCOMPARE(copyBtn->property("text").toString(), longPattern);
	const qreal maxX = flick->property("contentWidth").toReal() - flick->width();
	QVERIFY(maxX > 0.0);
	const QPointF flickCenter = flick->mapToScene(QPointF(flick->width() / 2.0, flick->height() / 2.0));
	QWheelEvent wheelHoriz(flickCenter, window.mapToGlobal(flickCenter), QPoint(), QPoint(-120, 0),
	                       Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &wheelHoriz);
	QVERIFY(wheelHoriz.allPointsAccepted());
	QCOMPARE(flick->property("contentX").toReal(), std::min(maxX, 48.0));
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::findBodyShowsQueryBoxAndHorizontallyScrollsLongCriteria()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	const auto findPart = [](ToolState state, const QJsonObject& input, const std::optional<QString>& output, const QJsonValue& meta) {
		return refgui::proto::ToolPart{
			.callId = u"call-find"_s,
			.name = u"find"_s,
			.purpose = u"Find QML files"_s,
			.input = input,
			.state = state,
			.output = output,
			.meta = meta,
			.time = refgui::test::StartTime,
		};
	};
	const QJsonObject initialInput{
		{u"pattern"_s, u"*.qml"_s},
		{u"path"_s, u"gui/src/app"_s},
		{u"type"_s, u"file"_s},
		{u"limit"_s, 25},
	};

	ConversationModel model;
	model.reset({
		refgui::test::user(u"u1"_s, u"Find QML files"_s),
		refgui::test::assistant(u"a1"_s, {findPart(ToolState::Running, initialInput, std::nullopt, {})}, false),
	});

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));
	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	int toolRow = -1;
	for(int row = 0; row < model.rowCount(); ++row)
	{
		if(model.index(row).data(ConversationModel::KindRole).toString() == u"tool"_s)
		{
			toolRow = row;
			break;
		}
	}
	QVERIFY(toolRow >= 0);

	QQuickItem* toolBlock = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, toolBlock), Q_ARG(int, toolRow));
		return toolBlock != nullptr;
	}());
	QVERIFY(QMetaObject::invokeMethod(toolBlock, "toggleExpanded"));
	QVERIFY(toolBlock->property("open").toBool());

	const auto findByName = [](QQuickItem* root, const QString& name) -> QQuickItem* {
		const std::function<QQuickItem*(QQuickItem*)> walk = [&](QQuickItem* item) -> QQuickItem* {
			if(!item)
				return nullptr;
			if(item->objectName() == name)
				return item;
			for(QQuickItem* child : item->childItems())
			{
				if(QQuickItem* found = walk(child))
					return found;
			}
			return nullptr;
		};
		return walk(root);
	};

	QQuickItem* queryBox = nullptr;
	QTRY_VERIFY([&] {
		queryBox = findByName(toolBlock, u"findQueryBox"_s);
		return queryBox != nullptr && queryBox->isVisible();
	}());
	QTRY_VERIFY(toolBlock->height() >= HeaderHeight + queryBox->height() && !toolBlock->property("folding").toBool());

	QQuickItem* patternText = findByName(queryBox, u"queryPatternText"_s);
	QVERIFY(patternText != nullptr && patternText->isVisible());
	QCOMPARE(patternText->property("text").toString(), u"*.qml"_s);
	QCOMPARE(patternText->property("truncated").toBool(), false);

	const auto filterKey = [&](const QString& objName) -> QString {
		QQuickItem* item = findByName(queryBox, objName);
		return (item && item->isVisible()) ? item->property("keyText").toString() : QString();
	};
	const auto filterValue = [&](const QString& objName) -> QString {
		QQuickItem* item = findByName(queryBox, objName);
		return (item && item->isVisible()) ? item->property("valueText").toString() : QString();
	};
	QTRY_COMPARE(filterKey(u"findPathFilter"_s), u"path"_s);
	QCOMPARE(filterValue(u"findPathFilter"_s), u"gui/src/app"_s);
	QCOMPARE(filterKey(u"findTypeFilter"_s), u"type"_s);
	QCOMPARE(filterValue(u"findTypeFilter"_s), u"files only"_s);
	QCOMPARE(filterKey(u"findLimitFilter"_s), u"limit"_s);
	QCOMPARE(filterValue(u"findLimitFilter"_s), u"25"_s);

	model.setPart(u"a1"_s, 0, findPart(ToolState::Done, initialInput, u"gui/src/app/QueryBox.qml\ngui/src/app/GrepBody.qml\n"_s, QJsonObject{{u"count"_s, 2}}));
	QTRY_VERIFY(queryBox->isVisible());
	QCOMPARE(patternText->property("text").toString(), u"*.qml"_s);

	// Long pattern and long path stay untruncated and scroll horizontally.
	const QString longPattern = u"**/*very_long_component_or_controller_implementation_pattern_that_exceeds_card_width*.qml"_s;
	const QString longPath = u"/home/example/workspace/services/platform/modules/search/nested/directory/tree/components"_s;
	model.setPart(u"a1"_s, 0, findPart(ToolState::Done, QJsonObject{
		{u"pattern"_s, longPattern},
		{u"path"_s, longPath},
		{u"type"_s, u"dir"_s},
	}, u""_s, QJsonObject{{u"count"_s, 0}}));
	QTRY_COMPARE(patternText->property("text").toString(), longPattern);
	QCOMPARE(patternText->property("truncated").toBool(), false);
	QTRY_COMPARE(filterValue(u"findPathFilter"_s), longPath);
	QTRY_COMPARE(filterValue(u"findTypeFilter"_s), u"dirs only"_s);
	QTRY_VERIFY(findByName(queryBox, u"findLimitFilter"_s) == nullptr);
	QQuickItem* flick = findByName(queryBox, u"queryBoxFlick"_s);
	QVERIFY(flick);
	QTRY_VERIFY(flick->width() > 0.0 && flick->height() > 0.0 && flick->property("contentWidth").toReal() > flick->width());
	QVERIFY(flick->property("interactive").toBool());
	QCOMPARE(flick->property("contentX").toReal(), 0.0);
	QTRY_VERIFY(!toolBlock->property("folding").toBool() && !toolBlock->property("easing").toBool());

	QQuickItem* copyBtn = findByName(queryBox, u"queryCopyButton"_s);
	QVERIFY(copyBtn != nullptr);
	QCOMPARE(copyBtn->property("text").toString(), longPattern);
	const qreal maxX = flick->property("contentWidth").toReal() - flick->width();
	QVERIFY(maxX > 0.0);
	const QPointF flickCenter = flick->mapToScene(QPointF(flick->width() / 2.0, flick->height() / 2.0));
	QWheelEvent wheelHoriz(flickCenter, window.mapToGlobal(flickCenter), QPoint(), QPoint(-120, 0),
	                       Qt::NoButton, Qt::NoModifier, Qt::NoScrollPhase, false);
	QCoreApplication::sendEvent(&window, &wheelHoriz);
	QVERIFY(wheelHoriz.allPointsAccepted());
	QCOMPARE(flick->property("contentX").toReal(), std::min(maxX, 48.0));
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::findBodyShowsOutputTextOnErrorAndZeroMatches()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	const auto findPart = [](ToolState state, const QJsonObject& input, const std::optional<QString>& output, const QJsonValue& meta) {
		return refgui::proto::ToolPart{
			.callId = u"call-find-status"_s,
			.name = u"find"_s,
			.purpose = u"Find QML files"_s,
			.input = input,
			.state = state,
			.output = output,
			.meta = meta,
			.time = refgui::test::StartTime,
		};
	};
	const QJsonObject input{
		{u"pattern"_s, u"*.qml"_s},
		{u"path"_s, u"gui/src/app"_s},
	};

	ConversationModel model;
	model.reset({
		refgui::test::user(u"u1"_s, u"Find QML files"_s),
		refgui::test::assistant(u"a1"_s, {findPart(ToolState::Error, input, u"Not a directory: missing"_s, {})}),
	});

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	int toolRow = -1;
	for(int row = 0; row < model.rowCount(); ++row)
	{
		if(model.index(row).data(ConversationModel::KindRole).toString() == u"tool"_s)
		{
			toolRow = row;
			break;
		}
	}
	QVERIFY(toolRow >= 0);

	QQuickItem* toolBlock = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, toolBlock), Q_ARG(int, toolRow));
		return toolBlock != nullptr;
	}());
	QVERIFY(QMetaObject::invokeMethod(toolBlock, "toggleExpanded"));
	QVERIFY(toolBlock->property("open").toBool());

	const auto findByName = [](QQuickItem* root, const QString& name) -> QQuickItem* {
		const std::function<QQuickItem*(QQuickItem*)> walk = [&](QQuickItem* item) -> QQuickItem* {
			if(!item)
				return nullptr;
			if(item->objectName() == name)
				return item;
			for(QQuickItem* child : item->childItems())
			{
				if(QQuickItem* found = walk(child))
					return found;
			}
			return nullptr;
		};
		return walk(root);
	};

	QQuickItem* queryBox = nullptr;
	QQuickItem* pathsColumn = nullptr;
	QQuickItem* outputText = nullptr;
	QTRY_VERIFY([&] {
		queryBox = findByName(toolBlock, u"findQueryBox"_s);
		pathsColumn = findByName(toolBlock, u"findPathsColumn"_s);
		outputText = findByName(toolBlock, u"findOutputText"_s);
		return queryBox != nullptr && queryBox->isVisible() && pathsColumn != nullptr && outputText != nullptr;
	}());
	QTRY_VERIFY(!toolBlock->property("folding").toBool());

	QObject* pathsRepeater = pathsColumn->findChild<QObject*>(u"findPathsRepeater"_s);
	QVERIFY(pathsRepeater != nullptr);

	// Error state: QueryBox stays visible, paths column stays empty, and OutputText renders the error in danger color.
	QVERIFY(queryBox->isVisible());
	QVERIFY(!pathsColumn->isVisible());
	QCOMPARE(pathsRepeater->property("count").toInt(), 0);
	QVERIFY(outputText->isVisible());
	QCOMPARE(outputText->property("text").toString(), u"Not a directory: missing"_s);
	const QColor errorColor = outputText->property("textColor").value<QColor>();
	QVERIFY(errorColor.isValid());

	// Zero-match state: QueryBox and OutputText render the no-matches message in muted color without fake path rows.
	const QString noMatchText = u"No files found matching `*.qml` in gui/src/app"_s;
	model.setPart(u"a1"_s, 0, findPart(ToolState::Done, input, noMatchText, QJsonObject{{u"count"_s, 0}}));
	QTRY_COMPARE(outputText->property("text").toString(), noMatchText);
	QVERIFY(queryBox->isVisible());
	QVERIFY(!pathsColumn->isVisible());
	QCOMPARE(pathsRepeater->property("count").toInt(), 0);
	QVERIFY(outputText->isVisible());
	QTRY_VERIFY(outputText->property("textColor").value<QColor>() != errorColor);

	// Populated results switch back to the paths column and hide OutputText.
	model.setPart(u"a1"_s, 0, findPart(ToolState::Done, input, u"gui/src/app/FindBody.qml\ngui/src/app/QueryBox.qml\n"_s, QJsonObject{{u"count"_s, 2}}));
	QTRY_VERIFY(pathsColumn->isVisible());
	QCOMPARE(pathsRepeater->property("count").toInt(), 2);
	QVERIFY(!outputText->isVisible());
	QVERIFY(queryBox->isVisible());

	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::bashBodyShowsTimeoutAndCwdBeforeCompletion()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	const auto bashPart = [](ToolState state, const QJsonObject& input, const std::optional<QString>& output = std::nullopt) {
		return refgui::proto::ToolPart{
			.callId = u"call-bash"_s,
			.name = u"bash"_s,
			.purpose = u"Run command"_s,
			.input = input,
			.state = state,
			.output = output,
			.time = refgui::test::StartTime,
		};
	};

	ConversationModel model;
	model.reset({
		refgui::test::user(u"u1"_s, u"Run sleep"_s),
		refgui::test::assistant(u"a1"_s, {bashPart(ToolState::Running, QJsonObject{{u"command"_s, u"sleep 1"_s}})}, false),
	});

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	int toolRow = -1;
	for(int row = 0; row < model.rowCount(); ++row)
	{
		if(model.index(row).data(ConversationModel::KindRole).toString() == u"tool"_s)
		{
			toolRow = row;
			break;
		}
	}
	QVERIFY(toolRow >= 0);

	QQuickItem* toolBlock = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, toolBlock), Q_ARG(int, toolRow));
		return toolBlock != nullptr;
	}());
	QVERIFY(QMetaObject::invokeMethod(toolBlock, "toggleExpanded"));
	QVERIFY(toolBlock->property("open").toBool());

	const auto findByName = [](QQuickItem* root, const QString& name) -> QQuickItem* {
		const std::function<QQuickItem*(QQuickItem*)> walk = [&](QQuickItem* item) -> QQuickItem* {
			if(!item)
				return nullptr;
			if(item->objectName() == name)
				return item;
			for(QQuickItem* child : item->childItems())
			{
				if(QQuickItem* found = walk(child))
					return found;
			}
			return nullptr;
		};
		return walk(root);
	};

	QQuickItem* configFlow = nullptr;
	QQuickItem* timeoutChip = nullptr;
	QQuickItem* cwdChip = nullptr;
	QTRY_VERIFY([&] {
		configFlow = findByName(toolBlock, u"bashConfigFlow"_s);
		timeoutChip = findByName(toolBlock, u"bashTimeoutChip"_s);
		cwdChip = findByName(toolBlock, u"bashCwdChip"_s);
		return configFlow != nullptr && timeoutChip != nullptr && cwdChip != nullptr && timeoutChip->isVisible();
	}());
	QCOMPARE(timeoutChip->property("text").toString(), u"timeout 120s"_s);
	QVERIFY(!cwdChip->isVisible());

	// Once done without explicit timeout, the default timeout chip hides.
	model.setPart(u"a1"_s, 0, bashPart(ToolState::Done, QJsonObject{{u"command"_s, u"sleep 1"_s}}, u"ok"_s));
	QTRY_VERIFY(!timeoutChip->isVisible());
	QVERIFY(!configFlow->isVisible());

	// Explicit timeout=0 and cwd remain visible across running and done states.
	model.setPart(u"a1"_s, 0, bashPart(ToolState::Running, QJsonObject{{u"command"_s, u"sleep 1"_s}, {u"timeout"_s, 0}, {u"cwd"_s, u"/tmp/work"_s}}));
	QTRY_VERIFY(timeoutChip->isVisible() && cwdChip->isVisible());
	QCOMPARE(timeoutChip->property("text").toString(), u"no timeout"_s);
	QCOMPARE(cwdChip->property("text").toString(), u"cwd /tmp/work"_s);

	model.setPart(u"a1"_s, 0, bashPart(ToolState::Done, QJsonObject{{u"command"_s, u"sleep 1"_s}, {u"timeout"_s, 45}, {u"cwd"_s, u"/tmp/work"_s}}, u"ok"_s));
	QTRY_VERIFY(timeoutChip->isVisible() && cwdChip->isVisible());
	QCOMPARE(timeoutChip->property("text").toString(), u"timeout 45s"_s);
	QCOMPARE(cwdChip->property("text").toString(), u"cwd /tmp/work"_s);
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::genericBodyShowsLiveOutputWhileRunning()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	const auto updatePart = [](ToolState state, const std::optional<QString>& output = std::nullopt, const QJsonObject& meta = {}, const QJsonValue& input = {}) {
		return refgui::proto::ToolPart{
			.callId = u"call-update"_s,
			.name = u"ref_update"_s,
			.purpose = u"Apply update"_s,
			.input = input,
			.state = state,
			.output = output,
			.meta = meta,
			.time = refgui::test::StartTime,
		};
	};

	ConversationModel model;
	model.reset({
		refgui::test::user(u"u1"_s, u"Apply update"_s),
		refgui::test::assistant(u"a1"_s, {updatePart(ToolState::Running, std::nullopt, QJsonObject{{u"live_output"_s, u"Downloading v0.2.8 (45%)"_s}})}, false),
	});

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	int toolRow = -1;
	for(int row = 0; row < model.rowCount(); ++row)
	{
		if(model.index(row).data(ConversationModel::KindRole).toString() == u"tool"_s)
		{
			toolRow = row;
			break;
		}
	}
	QVERIFY(toolRow >= 0);

	QQuickItem* toolBlock = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, toolBlock), Q_ARG(int, toolRow));
		return toolBlock != nullptr;
	}());
	QVERIFY(toolBlock->property("hasContent").toBool());
	QVERIFY(QMetaObject::invokeMethod(toolBlock, "toggleExpanded"));
	QVERIFY(toolBlock->property("open").toBool());

	const auto findByName = [](QQuickItem* root, const QString& name) -> QQuickItem* {
		const std::function<QQuickItem*(QQuickItem*)> walk = [&](QQuickItem* item) -> QQuickItem* {
			if(!item)
				return nullptr;
			if(item->objectName() == name)
				return item;
			for(QQuickItem* child : item->childItems())
			{
				if(QQuickItem* found = walk(child))
					return found;
			}
			return nullptr;
		};
		return walk(root);
	};

	QPointer<QQuickItem> outputText;
	QTRY_VERIFY([&] {
		outputText = findByName(toolBlock, u"toolOutputText"_s);
		return outputText && outputText->isVisible();
	}());
	QCOMPARE(outputText->property("text").toString(), u"Downloading v0.2.8 (45%)"_s);
	QVERIFY(!outputText->property("copyable").toBool());

	model.setPart(u"a1"_s, 0, updatePart(ToolState::Running, std::nullopt, QJsonObject{{u"live_output"_s, u"Verifying checksum..."_s}}));
	QTRY_VERIFY(outputText && outputText->property("text").toString() == u"Verifying checksum..."_s);
	QVERIFY(!outputText->property("copyable").toBool());

	model.setPart(u"a1"_s, 0, updatePart(ToolState::Done, u"Update ready"_s, QJsonObject{{u"live_output"_s, u"stale"_s}}));
	QTRY_VERIFY(outputText && outputText->property("text").toString() == u"Update ready"_s);
	QVERIFY(outputText->property("copyable").toBool());

	// Keep a non-empty input when testing the "(no output)" fallback so hasContent stays true and body stays open.
	model.setPart(u"a1"_s, 0, updatePart(ToolState::Done, std::nullopt, QJsonObject{}, QJsonObject{{u"action"_s, u"apply"_s}}));
	QVERIFY(toolBlock->property("hasContent").toBool());
	QVERIFY(toolBlock->property("open").toBool());
	QTRY_VERIFY([&] {
		outputText = findByName(toolBlock, u"toolOutputText"_s);
		return outputText && outputText->isVisible() && outputText->property("text").toString() == u"(no output)"_s;
	}());
	QVERIFY(!outputText->property("copyable").toBool());

	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::mathCardStreamsProgressively()
{
	refgui::math::MathService mathService;
	if(!mathService.isAvailable())
	{
		QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MATH") == 0,
		         "Math bundle mathjax-svg.global.js is required when REF_GUI_REQUIRE_MATH is set");
		QSKIP("Math bundle mathjax-svg.global.js is not embedded");
	}

	QQmlEngine engine;
	engine.addImageProvider(u"math"_s, new refgui::math::MathImageProvider(&mathService));
	engine.rootContext()->setContextProperty(u"MathRenderer"_s, &mathService);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/MathCard.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QSignalSpy trialSpy(&mathService, &refgui::math::MathService::trialFinished);
	std::unique_ptr<QObject> created(component.createWithInitialProperties({
		{u"streaming"_s, true},
		{u"content"_s, u"E = mc^2"_s},
	}));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* card = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(card);
	card->setParentItem(window.contentItem());
	card->setWidth(500.0);

	const auto findItem = [](QQuickItem* root, const auto& pred) -> QQuickItem* {
		const std::function<QQuickItem*(QQuickItem*)> walk = [&](QQuickItem* item) -> QQuickItem* {
			if(!item)
				return nullptr;
			if(pred(item))
				return item;
			for(QQuickItem* child : item->childItems())
			{
				if(QQuickItem* found = walk(child))
					return found;
			}
			return nullptr;
		};
		return walk(root);
	};
	QQuickItem* formulaImage = findItem(card, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickImage");
	});
	QQuickItem* errorText = findItem(card, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickText")
		       && item->property("text").toString().startsWith(u"Failed to render formula"_s);
	});
	QVERIFY(formulaImage);
	QVERIFY(errorText);
	QQuickItem* errorBanner = errorText->parentItem();
	QVERIFY(errorBanner);

	constexpr int ReadyImageStatus = 1; // QQuickImageBase::Ready
	constexpr int AsyncWaitTimeoutMs = 5000;
	QTRY_VERIFY_WITH_TIMEOUT(card->property("showFormula").toBool()
	                             && !card->property("lastValidUrl").toString().isEmpty()
	                             && formulaImage->property("status").toInt() == ReadyImageStatus,
	                         AsyncWaitTimeoutMs);
	const QString firstValidUrl = card->property("lastValidUrl").toString();
	QVERIFY(!errorBanner->isVisible());

	const qsizetype trialsBeforeInvalid = trialSpy.count();
	card->setProperty("content", u"E = mc^2 + \\frac{1"_s);
	QTest::qWait(250);
	QCOMPARE(trialSpy.count(), trialsBeforeInvalid);
	QCOMPARE(card->property("lastValidUrl").toString(), firstValidUrl);
	QVERIFY(card->property("showFormula").toBool());
	QVERIFY(!errorBanner->isVisible());
	QVERIFY(card->property("mathError").toString().isEmpty());

	const qsizetype trialsBeforeMathError = trialSpy.count();
	card->setProperty("content", u"a + b^2^3"_s);
	QTRY_VERIFY_WITH_TIMEOUT(trialSpy.count() > trialsBeforeMathError, AsyncWaitTimeoutMs);
	QCOMPARE(trialSpy.last().at(2).toBool(), false);
	QCOMPARE(card->property("lastValidUrl").toString(), firstValidUrl);
	QVERIFY(card->property("showFormula").toBool());
	QVERIFY(!errorBanner->isVisible());
	QVERIFY(card->property("mathError").toString().isEmpty());

	card->setProperty("content", u"E = mc^2 + \\frac{1}{2}"_s);
	QTRY_VERIFY_WITH_TIMEOUT(!card->property("lastValidUrl").toString().isEmpty()
	                             && card->property("lastValidUrl").toString() != firstValidUrl,
	                         AsyncWaitTimeoutMs);
	QTRY_COMPARE_WITH_TIMEOUT(formulaImage->property("status").toInt(), ReadyImageStatus, AsyncWaitTimeoutMs);
	QVERIFY(card->property("showFormula").toBool());
	QVERIFY(!errorBanner->isVisible());

	card->setProperty("content", u"\\frac{1"_s);
	card->setProperty("streaming", false);
	QTRY_VERIFY_WITH_TIMEOUT(errorBanner->isVisible() && !card->property("mathError").toString().isEmpty(), AsyncWaitTimeoutMs);
	QVERIFY(!card->property("showFormula").toBool());
	QVERIFY(card->property("lastValidUrl").toString().isEmpty());
}

void TestToolBlock::codeCardScrollsWithoutWrapping()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/CodeCard.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	const QString prefix = u"├── integration/plans/rc12-nowrap.md    中文目录说明末字\n│\t└── 子项\n\n└── "_s;
	const QString content = prefix + u"x"_s.repeated(96) + u"末字"_s;
	std::unique_ptr<QObject> created(component.createWithInitialProperties({
		{u"streaming"_s, true},
		{u"content"_s, prefix},
	}));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* card = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(card);

	constexpr qreal NarrowWidth = 180.0;
	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	card->setParentItem(window.contentItem());
	card->setWidth(NarrowWidth);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQuickItem* viewport = findChildByName(card, u"codeCardViewport"_s);
	QQuickItem* source = findChildByName(card, u"codeCardSource"_s);
	QVERIFY(viewport);
	QVERIFY(source);
	QTextDocument* doc = textDocumentOf(source);
	QVERIFY(doc);
	QCOMPARE(viewport->width(), NarrowWidth);
	QTRY_VERIFY(viewport->property("contentWidth").toReal() > viewport->width());
	QTRY_VERIFY(doc->begin().layout() && doc->begin().layout()->lineCount() == 1);

	card->setProperty("content", content);
	card->setProperty("streaming", false);
	QTRY_COMPARE(doc->toPlainText(), content);
	QCOMPARE(doc->blockCount(), 4);
	for(QTextBlock block = doc->begin(); block.isValid(); block = block.next())
	{
		QVERIFY(block.layout());
		QCOMPARE(block.layout()->lineCount(), 1);
	}
	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QVERIFY(QMetaObject::invokeMethod(source, "selectAll"));
	QVERIFY(QMetaObject::invokeMethod(source, "copy"));
	QCOMPARE(QGuiApplication::clipboard()->text(), content);

	QRectF endRect;
	QVERIFY(QMetaObject::invokeMethod(source, "positionToRectangle", Q_RETURN_ARG(QRectF, endRect), Q_ARG(int, doc->characterCount() - 1)));
	const qreal fullWidth = viewport->property("contentWidth").toReal();
	QVERIFY(endRect.x() > viewport->width());
	QVERIFY(viewport->setProperty("contentX", fullWidth - NarrowWidth));
	QVERIFY(viewport->boundingRect().contains(source->mapRectToItem(viewport, endRect)));

	card->setWidth(fullWidth + 20.0);
	QTRY_COMPARE(viewport->property("contentWidth").toReal(), viewport->width());
	QTRY_COMPARE(viewport->property("contentX").toReal(), 0.0);

	card->setWidth(NarrowWidth);
	QTRY_COMPARE(viewport->property("contentWidth").toReal(), fullWidth);
	QVERIFY(viewport->setProperty("contentX", fullWidth - NarrowWidth));
	QVERIFY(viewport->property("contentX").toReal() > 0.0);
	card->setProperty("content", u"short"_s);
	QTRY_COMPARE(viewport->property("contentWidth").toReal(), NarrowWidth);
	QTRY_COMPARE(viewport->property("contentX").toReal(), 0.0);
}

void TestToolBlock::mermaidCardStreamsProgressively()
{
	refgui::mermaid::MermaidService mermaidService;
	if(!mermaidService.isAvailable())
	{
		QVERIFY2(qEnvironmentVariableIntValue("REF_GUI_REQUIRE_MERMAID") == 0,
		         "Mermaid bundle pele.global.js is required when REF_GUI_REQUIRE_MERMAID is set");
		QSKIP("Mermaid bundle pele.global.js is not embedded");
	}

	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"mermaid"_s, new refgui::mermaid::MermaidImageProvider(&mermaidService));
	engine.rootContext()->setContextProperty(u"Mermaid"_s, &mermaidService);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/CodeCard.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QSignalSpy trialSpy(&mermaidService, &refgui::mermaid::MermaidService::trialFinished);
	QSignalSpy diagramFinishedSpy(&mermaidService, &refgui::mermaid::MermaidService::diagramFinished);
	std::unique_ptr<QObject> created(component.createWithInitialProperties({
		{u"language"_s, u"mermaid"_s},
		{u"streaming"_s, true},
		{u"content"_s, u"flowchart TD\n  A[Start] --> B[Next]\n  B --> "_s},
	}));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* card = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(card);
	card->setParentItem(window.contentItem());
	card->setWidth(500.0);

	const auto findItem = [](QQuickItem* root, const auto& pred) -> QQuickItem* {
		const std::function<QQuickItem*(QQuickItem*)> walk = [&](QQuickItem* item) -> QQuickItem* {
			if(!item)
				return nullptr;
			if(pred(item))
				return item;
			for(QQuickItem* child : item->childItems())
			{
				if(QQuickItem* found = walk(child))
					return found;
			}
			return nullptr;
		};
		return walk(root);
	};
	QQuickItem* diagramImage = findItem(card, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickImage");
	});
	QQuickItem* errorText = findItem(card, [](QQuickItem* item) {
		return QByteArray(item->metaObject()->className()).startsWith("QQuickText")
		       && item->property("text").toString().startsWith(u"Failed to render diagram"_s);
	});
	QVERIFY(diagramImage);
	QVERIFY(errorText);
	QQuickItem* errorBanner = errorText->parentItem();
	QVERIFY(errorBanner);

	constexpr int ReadyImageStatus = 1; // QQuickImageBase::Ready
	constexpr int AsyncWaitTimeoutMs = 5000;
	QTRY_VERIFY_WITH_TIMEOUT(card->property("showMermaidDiagram").toBool()
	                             && !card->property("lastValidDiagramUrl").toString().isEmpty()
	                             && diagramImage->property("status").toInt() == ReadyImageStatus,
	                         AsyncWaitTimeoutMs);
	const QString firstValidUrl = card->property("lastValidDiagramUrl").toString();
	QVERIFY(!errorBanner->isVisible());
	QQuickItem* viewport = findChildByName(card, u"codeCardViewport"_s);
	QVERIFY(viewport);
	QVERIFY(!viewport->isVisible());

	const qsizetype trialsBeforeInvalid = trialSpy.count();
	card->setProperty("content", u"not a valid mermaid diagram %%%%\nline2\nline3"_s);
	QTRY_VERIFY_WITH_TIMEOUT(trialSpy.count() > trialsBeforeInvalid, AsyncWaitTimeoutMs);
	QCOMPARE(trialSpy.last().at(2).toBool(), false);
	QCOMPARE(card->property("lastValidDiagramUrl").toString(), firstValidUrl);
	QVERIFY(card->property("showMermaidDiagram").toBool());
	QVERIFY(!errorBanner->isVisible());
	QVERIFY(card->property("mermaidError").toString().isEmpty());

	card->setProperty("content", u"flowchart TD\n  A[Start] --> B[Next]\n  B --> C[Done]\n  C --> "_s);
	QTRY_VERIFY_WITH_TIMEOUT(!card->property("lastValidDiagramUrl").toString().isEmpty()
	                             && card->property("lastValidDiagramUrl").toString() != firstValidUrl,
	                         AsyncWaitTimeoutMs);
	QTRY_COMPARE_WITH_TIMEOUT(diagramImage->property("status").toInt(), ReadyImageStatus, AsyncWaitTimeoutMs);
	QVERIFY(card->property("showMermaidDiagram").toBool());
	QVERIFY(!errorBanner->isVisible());

	const qsizetype trialsBeforeCpp = trialSpy.count();
	const qsizetype diagramsBeforeCpp = diagramFinishedSpy.count();
	std::unique_ptr<QObject> cppCreated(component.createWithInitialProperties({
		{u"language"_s, u"cpp"_s},
		{u"streaming"_s, true},
		{u"content"_s, u"#include <iostream>\nint main() {\n  return 0;\n}"_s},
	}));
	QVERIFY2(cppCreated, qPrintable(component.errorString()));
	auto* cppCard = qobject_cast<QQuickItem*>(cppCreated.get());
	QVERIFY(cppCard);
	cppCard->setParentItem(window.contentItem());
	cppCard->setWidth(500.0);
	cppCard->setProperty("content", u"#include <iostream>\nint main() {\n  int x = 1;\n  return x;\n}"_s);
	QTest::qWait(1500);
	QCOMPARE(diagramFinishedSpy.count(), diagramsBeforeCpp);
	QCOMPARE(trialSpy.count(), trialsBeforeCpp);
	for(int i = 0; i < trialSpy.count(); ++i)
	{
		QVERIFY(trialSpy.at(i).at(0).value<QObject*>() != cppCard);
	}
	QVERIFY(!cppCard->property("isMermaid").toBool());
	QVERIFY(!cppCard->property("showMermaidDiagram").toBool());
	QVERIFY(cppCard->property("lastValidDiagramUrl").toString().isEmpty());

	card->setProperty("content", u"not a valid mermaid diagram %%%%"_s);
	card->setProperty("streaming", false);
	QTRY_VERIFY_WITH_TIMEOUT(errorBanner->isVisible() && !card->property("mermaidError").toString().isEmpty(), AsyncWaitTimeoutMs);
	QVERIFY(!card->property("showMermaidDiagram").toBool());
	QVERIFY(card->property("lastValidDiagramUrl").toString().isEmpty());
	QVERIFY(viewport->isVisible());
	QVERIFY(viewport->height() > 0.0);
	QCOMPARE(errorBanner->y(), viewport->y() + viewport->height());
	QCOMPARE(card->height(), errorBanner->y() + errorBanner->height());
}

void TestToolBlock::lineViewRowsAlign()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	constexpr int RowCount = 200;
	constexpr int RowHeight = 18;
	constexpr qreal BaselineTolerance = 0.5 + 1.0 / 64.0;
	QVariantList rows;
	rows.reserve(RowCount);
	for(int i = 0; i < RowCount; ++i)
	{
		rows.append(makeRow(QString::number(i + 1), {}, u"const line_%1 = %1;"_s.arg(i), u"line"_s));
	}

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/LineView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.createWithInitialProperties({{u"rows"_s, rows}}));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* lineView = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(lineView);

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	lineView->setParentItem(window.contentItem());
	lineView->setWidth(600.0);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQuickItem* codeText = findChildByName(lineView, u"lineViewCode"_s);
	QVERIFY(codeText);
	QTextDocument* doc = textDocumentOf(codeText);
	QVERIFY(doc);
	QTRY_VERIFY(doc->blockCount() == RowCount
	            && doc->findBlockByNumber(RowCount - 1).layout() != nullptr
	            && doc->findBlockByNumber(RowCount - 1).layout()->lineCount() > 0);

	QRectF rect0;
	QVERIFY(QMetaObject::invokeMethod(codeText, "positionToRectangle", Q_RETURN_ARG(QRectF, rect0), Q_ARG(int, doc->findBlockByNumber(0).position())));
	const QFontMetricsF fm(codeText->property("font").value<QFont>());

	for(const int rowIdx : {0, 1, RowCount - 1})
	{
		const QTextBlock block = doc->findBlockByNumber(rowIdx);
		QVERIFY(block.isValid());
		QVERIFY(block.layout() != nullptr && block.layout()->lineCount() > 0);
		QRectF rect;
		QVERIFY(QMetaObject::invokeMethod(codeText, "positionToRectangle", Q_RETURN_ARG(QRectF, rect), Q_ARG(int, block.position())));
		const qreal deltaY = rect.y() - rect0.y();
		QVERIFY2(std::abs(deltaY - static_cast<qreal>(rowIdx * RowHeight)) <= 0.01,
		         qPrintable(u"row %1 deltaY=%2"_s.arg(rowIdx).arg(deltaY)));
		const qreal actualBaseline = codeText->y() + rect.y() + block.layout()->lineAt(0).ascent();
		const qreal expectedBaseline = static_cast<qreal>(rowIdx * RowHeight)
		                               + (static_cast<qreal>(RowHeight) - (fm.ascent() + fm.descent())) / 2.0 + fm.ascent();
		const qreal baselineDiff = std::abs(actualBaseline - expectedBaseline);
		QVERIFY2(baselineDiff <= BaselineTolerance,
		         qPrintable(u"row %1 actualBaseline=%2 expectedBaseline=%3"_s.arg(rowIdx).arg(actualBaseline).arg(expectedBaseline)));
	}
}

void TestToolBlock::lineViewCopiesCodeOnly()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	const QVariantList rows{
		makeRow(u"10"_s, u"+"_s, u"int alpha = 1;"_s, u"added"_s),
		makeRow(u"11"_s, u"-"_s, u"int beta = 2;"_s, u"removed"_s),
		makeRow(u"12"_s, {}, u"return alpha;"_s, u"context"_s),
	};

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/LineView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.createWithInitialProperties({{u"rows"_s, rows}}));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* lineView = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(lineView);

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	lineView->setParentItem(window.contentItem());
	lineView->setWidth(600.0);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQuickItem* codeText = findChildByName(lineView, u"lineViewCode"_s);
	QVERIFY(codeText);
	QTextDocument* doc = textDocumentOf(codeText);
	QVERIFY(doc);
	QTRY_COMPARE(doc->blockCount(), 3);

	QVERIFY(QMetaObject::invokeMethod(codeText, "selectAll"));
	QString selected = codeText->property("selectedText").toString();
	selected.replace(QChar(0x2029), u'\n');
	const QString expected = u"int alpha = 1;\nint beta = 2;\nreturn alpha;"_s;
	QCOMPARE(selected, expected);

	QGuiApplication::clipboard()->setText(u"sentinel"_s);
	QVERIFY(QMetaObject::invokeMethod(codeText, "copy"));
	QCOMPARE(QGuiApplication::clipboard()->text(), expected);
}

void TestToolBlock::lineViewHeaderMargin()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	const QVariantList rows{
		makeRow({}, {}, u"--- a/sample.cpp"_s, u"file"_s),
		makeRow({}, {}, u"+++ b/sample.cpp"_s, u"file"_s),
		makeRow({}, {}, u"@@ -1,2 +1,2 @@"_s, u"hunk"_s),
		makeRow({}, {}, u"int a = 1;"_s, u"context"_s),
		makeRow({}, u"-"_s, u"int b = 2;"_s, u"removed"_s),
		makeRow({}, u"+"_s, u"int b = 3;"_s, u"added"_s),
	};

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/LineView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.createWithInitialProperties({
		{u"rows"_s, rows},
		{u"filePath"_s, u"sample.cpp"_s},
		{u"highlightMode"_s, static_cast<int>(LineViewDocument::Mode::Diff)},
	}));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* lineView = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(lineView);

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	lineView->setParentItem(window.contentItem());
	lineView->setWidth(600.0);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQuickItem* codeText = findChildByName(lineView, u"lineViewCode"_s);
	QVERIFY(codeText);
	QTextDocument* doc = textDocumentOf(codeText);
	QVERIFY(doc);
	QTRY_COMPARE(doc->blockCount(), 6);

	const qreal signWidth = lineView->property("signWidth").toReal();
	QVERIFY(signWidth > 0.0);
	QCOMPARE(doc->findBlockByNumber(0).blockFormat().leftMargin(), 0.0);
	QCOMPARE(doc->findBlockByNumber(1).blockFormat().leftMargin(), 0.0);
	QCOMPARE(doc->findBlockByNumber(2).blockFormat().leftMargin(), 0.0);
	QCOMPARE(doc->findBlockByNumber(3).blockFormat().leftMargin(), signWidth);
	QCOMPARE(doc->findBlockByNumber(4).blockFormat().leftMargin(), signWidth);
	QCOMPARE(doc->findBlockByNumber(5).blockFormat().leftMargin(), signWidth);
}

void TestToolBlock::lineViewDiffSyntax()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/LineView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	{
		const QVariantList diffRows{
			makeRow({}, {}, u"@@ -1,1 +1,1 @@"_s, u"hunk"_s),
			makeRow({}, u"+"_s, u"int answer = 42; // comment"_s, u"added"_s),
		};
		std::unique_ptr<QObject> created(component.createWithInitialProperties({
			{u"rows"_s, diffRows},
			{u"filePath"_s, u"sample.cpp"_s},
			{u"highlightMode"_s, static_cast<int>(LineViewDocument::Mode::Diff)},
		}));
		QVERIFY2(created, qPrintable(component.errorString()));
		auto* lineView = qobject_cast<QQuickItem*>(created.get());
		QVERIFY(lineView);
		lineView->setParentItem(window.contentItem());
		lineView->setWidth(600.0);

		QQuickItem* codeText = findChildByName(lineView, u"lineViewCode"_s);
		QVERIFY(codeText);
		QTextDocument* doc = textDocumentOf(codeText);
		QVERIFY(doc);
		QTRY_COMPARE(doc->blockCount(), 2);

		const QVariantMap styles = lineView->property("styles").toMap();
		const QColor addedBase = styles.value(u"added"_s).toMap().value(u"color"_s).value<QColor>();
		const QColor hunkBase = styles.value(u"hunk"_s).toMap().value(u"color"_s).value<QColor>();
		QVERIFY(addedBase.isValid());
		QVERIFY(hunkBase.isValid());

		bool hasSyntaxColorOnAdded = false;
		const QTextBlock addedBlock = doc->findBlockByNumber(1);
		for(QTextBlock::iterator it = addedBlock.begin(); !it.atEnd(); ++it)
		{
			const QColor fg = it.fragment().charFormat().foreground().color();
			if(fg.isValid() && fg != addedBase)
			{
				hasSyntaxColorOnAdded = true;
				break;
			}
		}
		QVERIFY(hasSyntaxColorOnAdded);

		const QTextBlock hunkBlock = doc->findBlockByNumber(0);
		for(QTextBlock::iterator it = hunkBlock.begin(); !it.atEnd(); ++it)
		{
			QCOMPARE(it.fragment().charFormat().foreground().color(), hunkBase);
		}
	}

	{
		const QVariantList grepRows{
			makeRow(u"1"_s, {}, u"int ctx = 42; // context"_s, u"context"_s),
			makeRow(u"2"_s, {}, u"int hit = 99; // match"_s, u"match"_s),
			makeRow({}, {}, u"\u22ef"_s, u"gap"_s),
			makeRow(u"5"_s, {}, u"int plain = 7;"_s, u"line"_s),
		};
		std::unique_ptr<QObject> created(component.createWithInitialProperties({
			{u"rows"_s, grepRows},
			{u"filePath"_s, u"sample.cpp"_s},
			{u"highlightMode"_s, static_cast<int>(LineViewDocument::Mode::Source)},
		}));
		QVERIFY2(created, qPrintable(component.errorString()));
		auto* lineView = qobject_cast<QQuickItem*>(created.get());
		QVERIFY(lineView);
		lineView->setParentItem(window.contentItem());
		lineView->setWidth(600.0);

		QQuickItem* codeText = findChildByName(lineView, u"lineViewCode"_s);
		QVERIFY(codeText);
		QTextDocument* doc = textDocumentOf(codeText);
		QVERIFY(doc);
		QTRY_COMPARE(doc->blockCount(), 4);

		const QVariantMap styles = lineView->property("styles").toMap();
		const QColor mutedColor = styles.value(u"context"_s).toMap().value(u"color"_s).value<QColor>();
		const QColor baseTextColor = styles.value(u"line"_s).toMap().value(u"color"_s).value<QColor>();
		QVERIFY(mutedColor.isValid());
		QVERIFY(baseTextColor.isValid());

		const QTextBlock contextBlock = doc->findBlockByNumber(0);
		for(QTextBlock::iterator it = contextBlock.begin(); !it.atEnd(); ++it)
		{
			QCOMPARE(it.fragment().charFormat().foreground().color(), mutedColor);
		}

		bool hasSyntaxColorOnMatch = false;
		const QTextBlock matchBlock = doc->findBlockByNumber(1);
		for(QTextBlock::iterator it = matchBlock.begin(); !it.atEnd(); ++it)
		{
			const QColor fg = it.fragment().charFormat().foreground().color();
			if(fg.isValid() && fg != baseTextColor)
			{
				hasSyntaxColorOnMatch = true;
				break;
			}
		}
		QVERIFY(hasSyntaxColorOnMatch);

		const QTextBlock gapBlock = doc->findBlockByNumber(2);
		QCOMPARE(gapBlock.text(), u"\u22ef"_s);
		for(QTextBlock::iterator it = gapBlock.begin(); !it.atEnd(); ++it)
		{
			QCOMPARE(it.fragment().charFormat().foreground().color(), mutedColor);
		}
	}
}

void TestToolBlock::commandBoxHighlightsBash()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/CommandBox.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.createWithInitialProperties({
		{u"command"_s, u"echo \"hello\" && git status # comment"_s},
		{u"copyable"_s, true},
	}));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* commandBox = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(commandBox);

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	commandBox->setParentItem(window.contentItem());
	commandBox->setWidth(500.0);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQuickItem* commandEdit = findChildByName(commandBox, u"commandText"_s);
	QVERIFY(commandEdit);
	QCOMPARE(commandEdit->property("textFormat").toInt(), 0); // TextEdit.PlainText
	QVERIFY(commandEdit->property("readOnly").toBool());
	QVERIFY(commandEdit->property("selectByMouse").toBool());
	QTextDocument* doc = textDocumentOf(commandEdit);
	QVERIFY(doc);
	QTRY_VERIFY(hasNonEmptyLayoutFormats(doc));
}

void TestToolBlock::outputTextJson()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/OutputText.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	{
		std::unique_ptr<QObject> created(component.createWithInitialProperties({
			{u"text"_s, u"{\n  \"key\": \"value\",\n  \"count\": 42\n}"_s},
			{u"language"_s, u"JSON"_s},
		}));
		QVERIFY2(created, qPrintable(component.errorString()));
		auto* output = qobject_cast<QQuickItem*>(created.get());
		QVERIFY(output);
		output->setParentItem(window.contentItem());
		output->setWidth(500.0);

		QQuickItem* body = findChildTextEdit(output);
		QVERIFY(body);
		QTextDocument* doc = textDocumentOf(body);
		QVERIFY(doc);
		const QColor textColor = body->property("color").value<QColor>();
		QVERIFY(textColor.isValid());
		QTRY_VERIFY(hasNonEmptyLayoutFormats(doc));

		output->setProperty("language", u""_s);
		QTRY_VERIFY(!hasNonEmptyLayoutFormats(doc));
		QCOMPARE(body->property("color").value<QColor>(), textColor);
	}

	{
		std::unique_ptr<QObject> created(component.createWithInitialProperties({
			{u"text"_s, u"{\"plain\": true}"_s},
			{u"language"_s, u""_s},
		}));
		QVERIFY2(created, qPrintable(component.errorString()));
		auto* output = qobject_cast<QQuickItem*>(created.get());
		QVERIFY(output);
		output->setParentItem(window.contentItem());
		output->setWidth(500.0);

		QQuickItem* body = findChildTextEdit(output);
		QVERIFY(body);
		QCOMPARE(body->property("textFormat").toInt(), 0); // TextEdit.PlainText
		QTextDocument* doc = textDocumentOf(body);
		QVERIFY(doc);
		QTest::qWait(50);
		QVERIFY(!hasNonEmptyLayoutFormats(doc));
	}
}

void TestToolBlock::permissionCommandUsesCommandBox()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/PermissionSection.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.createWithInitialProperties({
		{u"input"_s, QVariantMap{{u"command"_s, u"git status --short"_s}, {u"path"_s, u"src/main.cpp"_s}}},
		{u"open"_s, true},
		{u"othersWaiting"_s, 0},
		{u"preview"_s, QVariantMap{{u"diff"_s, u"+int x = 1;\n-int x = 0;"_s}, {u"added"_s, 1}, {u"removed"_s, 1}}},
	}));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* section = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(section);

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	section->setParentItem(window.contentItem());
	section->setWidth(600.0);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQuickItem* commandEdit = nullptr;
	QTRY_VERIFY((commandEdit = findChildByName(section, u"commandText"_s)) != nullptr);
	QVERIFY(commandEdit->isVisible());
	QCOMPARE(commandEdit->property("text").toString(), u"git status --short"_s);
	QQuickItem* lineViewCode = findChildByName(section, u"lineViewCode"_s);
	QVERIFY(lineViewCode);
	QQuickItem* previewDiffView = nullptr;
	const std::function<void(QQuickItem*)> findLineView = [&](QQuickItem* item) {
		if(!item || previewDiffView)
			return;
		if(item->property("highlightMode").isValid())
		{
			previewDiffView = item;
			return;
		}
		for(QQuickItem* child : item->childItems())
			findLineView(child);
	};
	findLineView(section);
	QVERIFY(previewDiffView);
	QCOMPARE(previewDiffView->property("filePath").toString(), u"src/main.cpp"_s);
	QCOMPARE(previewDiffView->property("highlightMode").toInt(), static_cast<int>(LineViewDocument::Mode::Diff));
	QTextDocument* diffDoc = textDocumentOf(lineViewCode);
	QVERIFY(diffDoc);
	QTRY_COMPARE(diffDoc->blockCount(), 2);
	const QColor addedBase = previewDiffView->property("styles").toMap().value(u"added"_s).toMap().value(u"color"_s).value<QColor>();
	bool hasSyntaxColor = false;
	const QTextBlock addedBlock = diffDoc->findBlockByNumber(0);
	for(QTextBlock::iterator it = addedBlock.begin(); !it.atEnd(); ++it)
	{
		const QColor fg = it.fragment().charFormat().foreground().color();
		if(fg.isValid() && fg != addedBase)
		{
			hasSyntaxColor = true;
			break;
		}
	}
	QVERIFY(hasSyntaxColor);
}

void TestToolBlock::lineViewSanitizesLineSeparators()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	const QVariantList rows{
		makeRow(u"1"_s, {}, u"a\r"_s, u"line"_s),
		makeRow(u"2"_s, {}, u"b\u2028c\u2029d"_s, u"line"_s),
		makeRow(u"3"_s, {}, u"int x;\uFDD0\uFDD1"_s, u"line"_s),
	};

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/LineView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.createWithInitialProperties({
		{u"rows"_s, rows},
		{u"filePath"_s, u"sample.cpp"_s},
		{u"highlightMode"_s, static_cast<int>(LineViewDocument::Mode::Source)},
	}));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* lineView = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(lineView);

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	lineView->setParentItem(window.contentItem());
	lineView->setWidth(600.0);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQuickItem* codeText = findChildByName(lineView, u"lineViewCode"_s);
	QVERIFY(codeText);
	QTextDocument* doc = textDocumentOf(codeText);
	QVERIFY(doc);
	QTRY_VERIFY(doc->blockCount() == rows.size()
	            && doc->findBlockByNumber(static_cast<int>(rows.size()) - 1).layout() != nullptr
	            && doc->findBlockByNumber(static_cast<int>(rows.size()) - 1).layout()->lineCount() > 0);

	QCOMPARE(doc->blockCount(), static_cast<int>(rows.size()));
	for(int i = 0; i < static_cast<int>(rows.size()); ++i)
	{
		const QTextBlock block = doc->findBlockByNumber(i);
		QVERIFY(block.isValid());
		QVERIFY(block.layout() != nullptr);
		QCOMPARE(block.layout()->lineCount(), 1);
	}
	QCOMPARE(doc->findBlockByNumber(0).text(), u"a"_s);
	QVERIFY(!doc->findBlockByNumber(0).text().contains(QChar::ReplacementCharacter));
	QCOMPARE(doc->findBlockByNumber(1).text(), u"b\uFFFDc\uFFFDd"_s);
	QCOMPARE(doc->findBlockByNumber(2).text(), u"int x;\uFFFD\uFFFD"_s);
}

void TestToolBlock::diffBodyHidesInputAndSuccessOutputButShowsErrorOutput()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	const auto editPart = [](const QString& name, ToolState state, const std::optional<QString>& output, const QJsonObject& meta) {
		return refgui::proto::ToolPart{
			.callId = u"call-diff"_s,
			.name = name,
			.purpose = u"Modify file"_s,
			.input = QJsonObject{{u"path"_s, u"src/sample.cpp"_s}, {u"tag"_s, u"a1b2"_s}},
			.state = state,
			.output = output,
			.meta = meta,
			.time = refgui::test::StartTime,
		};
	};
	const QJsonObject diffMeta{
		{u"path"_s, u"src/sample.cpp"_s},
		{u"diff"_s, u"@@ -1,1 +1,1 @@\n-int a = 1;\n+int a = 2;\n"_s},
		{u"added"_s, 1},
		{u"removed"_s, 1},
		{u"warnings"_s, QJsonArray{u"Recovered: file changed since read"_s}},
	};

	ConversationModel model;
	model.reset({
		refgui::test::user(u"u1"_s, u"Edit file"_s),
		refgui::test::assistant(u"a1"_s, {editPart(u"edit"_s, ToolState::Done, u"Edited src/sample.cpp"_s, diffMeta)}),
	});

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	int toolRow = -1;
	for(int row = 0; row < model.rowCount(); ++row)
	{
		if(model.index(row).data(ConversationModel::KindRole).toString() == u"tool"_s)
		{
			toolRow = row;
			break;
		}
	}
	QVERIFY(toolRow >= 0);

	QQuickItem* toolBlock = nullptr;
	QTRY_VERIFY([&] {
		QMetaObject::invokeMethod(view, "itemAtIndex", Q_RETURN_ARG(QQuickItem*, toolBlock), Q_ARG(int, toolRow));
		return toolBlock != nullptr;
	}());
	QVERIFY(QMetaObject::invokeMethod(toolBlock, "toggleExpanded"));
	QVERIFY(toolBlock->property("open").toBool());

	QQuickItem* card = toolBlock->childItems().last()->childItems().first();
	QQuickItem* bodyLoader = findLoader(card->findChild<QQuickItem*>(u"toolCardBody"_s));
	QVERIFY(bodyLoader);
	QQuickItem* toolBody = nullptr;
	QTRY_VERIFY([&] {
		toolBody = bodyLoader->property("item").value<QQuickItem*>();
		return toolBody != nullptr && toolBody->height() > 0;
	}());

	const auto hasVisibleText = [](QQuickItem* root, const QString& needle) {
		const std::function<bool(QQuickItem*)> walk = [&](QQuickItem* item) {
			if(!item || !item->isVisible())
				return false;
			if(QByteArray(item->metaObject()->className()).startsWith("QQuickText")
			   && item->property("text").toString().contains(needle))
			{
				return true;
			}
			for(QQuickItem* child : item->childItems())
			{
				if(walk(child))
					return true;
			}
			return false;
		};
		return walk(root);
	};

	// Done with diff: shows diff and warnings, hides Input and Output.
	QTRY_VERIFY(findChildByName(toolBody, u"lineViewCode"_s) != nullptr);
	QVERIFY(hasVisibleText(toolBody, u"Recovered: file changed since read"_s));
	QVERIFY(!hasVisibleText(toolBody, u"Input"_s));
	QVERIFY(!hasVisibleText(toolBody, u"Output"_s));
	QQuickItem* outputText = findChildByName(toolBody, u"toolOutputText"_s);
	QVERIFY(!outputText || !outputText->isVisible());

	// Error with diff: still shows error Output while keeping Input hidden.
	model.setPart(u"a1"_s, 0, editPart(u"write"_s, ToolState::Error, u"Check failed"_s, diffMeta));
	QTRY_VERIFY([&] {
		outputText = findChildByName(toolBody, u"toolOutputText"_s);
		return outputText != nullptr && outputText->isVisible() && outputText->property("text").toString() == u"Check failed"_s;
	}());
	QVERIFY(!hasVisibleText(toolBody, u"Input"_s));
	QVERIFY(hasVisibleText(toolBody, u"Output"_s));

	// Error without diff: falls back to GenericBody with Input and Output.
	model.setPart(u"a1"_s, 0, editPart(u"edit"_s, ToolState::Error, u"tag mismatch"_s, {}));
	QTRY_VERIFY(hasVisibleText(toolBody, u"Input"_s));
	QTRY_VERIFY([&] {
		outputText = findChildByName(toolBody, u"toolOutputText"_s);
		return outputText != nullptr && outputText->isVisible() && outputText->property("text").toString() == u"tag mismatch"_s;
	}());

	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::lineViewTabStopAndContentWidth()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	const QVariantList rows{
		makeRow(u"1"_s, u"+"_s, u"\t\tconst label = \"中文宽度测试\";"_s, u"added"_s),
	};

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/LineView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	std::unique_ptr<QObject> created(component.createWithInitialProperties({
		{u"rows"_s, rows},
	}));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* lineView = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(lineView);

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	lineView->setParentItem(window.contentItem());
	lineView->setWidth(120.0);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	QQuickItem* codeText = findChildByName(lineView, u"lineViewCode"_s);
	QVERIFY(codeText);
	QTextDocument* doc = textDocumentOf(codeText);
	QVERIFY(doc);
	QTRY_VERIFY(doc->blockCount() == 1
	            && doc->findBlockByNumber(0).layout() != nullptr
	            && doc->findBlockByNumber(0).layout()->lineCount() > 0);

	const QFontMetricsF fm(codeText->property("font").value<QFont>());
	const qreal charWidth = fm.horizontalAdvance(u'0');
	const qreal tabStopDistance = codeText->property("tabStopDistance").toReal();
	const qreal expectedTabStop = std::max<qreal>(1.0, charWidth * 4.0);
	QVERIFY2(std::abs(tabStopDistance - expectedTabStop) <= 2.0,
	         qPrintable(u"tabStopDistance=%1 charWidth*4=%2"_s.arg(tabStopDistance).arg(charWidth * 4.0)));
	QVERIFY2(tabStopDistance < 60.0,
	         qPrintable(u"tabStopDistance=%1 charWidth*4=%2"_s.arg(tabStopDistance).arg(charWidth * 4.0)));

	QQuickItem* scroller = nullptr;
	for(QQuickItem* child : lineView->childItems())
	{
		if(QByteArray(child->metaObject()->className()).startsWith("QQuickFlickable"))
		{
			scroller = child;
			break;
		}
	}
	QVERIFY(scroller);
	QTRY_VERIFY(codeText->property("contentWidth").toReal() > 0.0);

	const qreal sidePadding = lineView->property("sidePadding").toReal();
	const qreal gutterWidth = lineView->property("gutterWidth").toReal();
	const qreal expectedWidth = sidePadding + gutterWidth + std::ceil(codeText->property("contentWidth").toReal()) + sidePadding;
	QTRY_VERIFY(std::abs(scroller->property("contentWidth").toReal() - std::max<qreal>(scroller->width(), expectedWidth)) <= 1.0);
}

void TestToolBlock::readOnlyChatViewHidesDelayedAndUndoAndPermissionButtons()
{
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);

	refgui::proto::Message delayedMsg = refgui::test::assistant(u"a1"_s, {refgui::test::tool(u"bash"_s, u"Sleep briefly"_s, ToolState::Delayed)}, false);
	auto permTool = std::get<refgui::proto::ToolPart>(refgui::test::tool(u"edit"_s, u"Edit file"_s, ToolState::AwaitingPermission));
	permTool.input = QJsonObject{{u"path"_s, u"/work/a.txt"_s}};
	refgui::proto::Message permMsg = refgui::test::assistant(u"a2"_s, {permTool}, false);
	ConversationModel model;
	model.reset({refgui::test::user(u"u1"_s, u"Run"_s), delayedMsg, permMsg});
	model.setPermission(refgui::proto::PermissionRequest{
		.sessionId = u"s1"_s,
		.messageId = u"a2"_s,
		.callId = permTool.callId,
		.tool = permTool.name,
		.purpose = permTool.purpose,
		.input = permTool.input,
		.time = refgui::test::StartTime,
		.preview = refgui::proto::EditPreview{.diff = u"+hi"_s, .added = 1, .removed = 0, .truncated = false},
	});

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/ChatView.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));
	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	std::unique_ptr<QObject> created(component.create());
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* view = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(view);
	view->setParentItem(window.contentItem());
	view->setWidth(WindowWidth);
	view->setHeight(WindowHeight);
	view->setProperty("readOnly", true);
	view->setProperty("model", QVariant::fromValue<QObject*>(&model));

	QTRY_VERIFY(findChildByName(view, u"toolDelayRunNowButton"_s) != nullptr);
	QQuickItem* runNowBtn = findChildByName(view, u"toolDelayRunNowButton"_s);
	QQuickItem* cancelBtn = findChildByName(view, u"toolDelayCancelButton"_s);
	QVERIFY(!runNowBtn->isVisible());
	QVERIFY(!cancelBtn->isVisible());

	const auto hasVisibleText = [](QQuickItem* root, const QString& needle) {
		const std::function<bool(QQuickItem*)> walk = [&](QQuickItem* item) {
			if(!item || !item->isVisible())
				return false;
			if(QByteArray(item->metaObject()->className()).startsWith("QQuickText")
			   && item->property("text").toString() == needle)
			{
				return true;
			}
			for(QQuickItem* child : item->childItems())
			{
				if(walk(child))
				{
					return true;
				}
			}
			return false;
		};
		return walk(root);
	};
	QTRY_VERIFY(hasVisibleText(view, u"Preview"_s));
	QVERIFY(hasVisibleText(view, u"/work/a.txt"_s));
	QVERIFY(!hasVisibleText(view, u"Allow"_s));
	QVERIFY(!hasVisibleText(view, u"Allow for session"_s));
	QVERIFY(!hasVisibleText(view, u"Deny"_s));
	QTRY_VERIFY(hasVisibleText(view, u"Copy"_s));
	view->setProperty("model", QVariant::fromValue<QObject*>(nullptr));
}

void TestToolBlock::svgCardWaitsForFenceAndFallsBack()
{
	refgui::mermaid::MermaidService mermaidService;
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"mermaid"_s, new refgui::mermaid::MermaidImageProvider(&mermaidService));
	engine.rootContext()->setContextProperty(u"Mermaid"_s, &mermaidService);

	QQmlComponent component(&engine, QUrl(u"qrc:/qt/qml/RefGui/CodeCard.qml"_s));
	QVERIFY2(component.isReady(), qPrintable(component.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	constexpr int AsyncWaitTimeoutMs = 5000;
	// 1. Streaming SVG previews progressively, retains lastValid on bad frame, and falls back to plain source if stopped without closing fence.
	QSignalSpy trialSpy(&mermaidService, &refgui::mermaid::MermaidService::trialFinished);
	std::unique_ptr<QObject> created(component.createWithInitialProperties({
		{u"language"_s, u"SVG"_s},
		{u"streaming"_s, true},
		{u"fenceClosed"_s, false},
		{u"content"_s, u"<svg viewBox=\"0 0 120 60\"><rect x=\"0\" y=\"0\" width=\"60\" height=\"30\" fill=\"#325aaf\"/><cir"_s},
	}));
	QVERIFY2(created, qPrintable(component.errorString()));
	auto* card = qobject_cast<QQuickItem*>(created.get());
	QVERIFY(card);
	card->setParentItem(window.contentItem());
	card->setWidth(500.0);

	QQuickItem* viewport = findChildByName(card, u"codeCardViewport"_s);
	QQuickItem* errorBanner = findChildByName(card, u"codeCardErrorBanner"_s);
	QVERIFY(viewport);
	QVERIFY(errorBanner);
	QTRY_VERIFY_WITH_TIMEOUT(card->property("showSvgDiagram").toBool() && !card->property("lastValidDiagramUrl").toString().isEmpty(), AsyncWaitTimeoutMs);
	QVERIFY(!viewport->isVisible());
	QVERIFY(!errorBanner->isVisible());
	const QString firstTrialUrl = card->property("lastValidDiagramUrl").toString();

	// Invalid streaming frame keeps previous valid diagram without showing an error.
	const qsizetype trialsBeforeBad = trialSpy.count();
	card->setProperty("content", u"<svg viewBox=\"0 0 0 0\"><rect width=\"10\" height=\"10\"/>"_s);
	QTRY_VERIFY_WITH_TIMEOUT(trialSpy.count() > trialsBeforeBad, AsyncWaitTimeoutMs);
	QCOMPARE(trialSpy.last().at(2).toBool(), false);
	QCOMPARE(card->property("lastValidDiagramUrl").toString(), firstTrialUrl);
	QVERIFY(card->property("showSvgDiagram").toBool());
	QVERIFY(!errorBanner->isVisible());

	// Truncated stream ends without closing fence -> falls back to plain source with no error banner.
	card->setProperty("streaming", false);
	QTRY_VERIFY(!card->property("showSvgDiagram").toBool());
	QVERIFY(viewport->isVisible());
	QVERIFY(!errorBanner->isVisible());
	QVERIFY(card->property("diagramError").toString().isEmpty());

	// 2. Non-streaming closed valid SVG renders diagram, preserves raw source on toggle/copy, and toggles backdrop.
	const QString rawValidSvg = u"<!-- raw comment -->\n<svg viewBox=\"0 0 120 60\"><rect width=\"120\" height=\"60\" fill=\"#325aaf\"/></svg>"_s;
	card->setProperty("content", rawValidSvg);
	card->setProperty("fenceClosed", true);
	QTRY_VERIFY_WITH_TIMEOUT(card->property("showSvgDiagram").toBool(), AsyncWaitTimeoutMs);
	QVERIFY(!viewport->isVisible());
	QVERIFY(!errorBanner->isVisible());
	QQuickItem* toggleBtn = findChildByName(card, u"diagramToggleButton"_s);
	QQuickItem* backdropBtn = findChildByName(card, u"svgBackdropButton"_s);
	QVERIFY(toggleBtn && toggleBtn->isVisible());
	QVERIFY(backdropBtn && backdropBtn->isVisible());
	const QString initialBackdrop = card->property("svgBackdropName").toString();
	QMetaObject::invokeMethod(backdropBtn, "clicked");
	QVERIFY(card->property("svgBackdropName").toString() != initialBackdrop);
	// Toggle to source and verify raw text matches original input.
	QMetaObject::invokeMethod(toggleBtn, "clicked");
	QVERIFY(!card->property("showSvgDiagram").toBool());
	QVERIFY(viewport->isVisible());
	QQuickItem* sourceEdit = findChildByName(card, u"codeCardSource"_s);
	QVERIFY(sourceEdit);
	QCOMPARE(sourceEdit->property("text").toString(), rawValidSvg);
	QMetaObject::invokeMethod(toggleBtn, "clicked");
	QVERIFY(card->property("showSvgDiagram").toBool());

	// 3. Closed unsafe SVG falls back to raw source with short error banner (no XML echo).
	const QString unsafeSvg = u"<svg viewBox=\"0 0 20 20\"><script>alert('secret')</script></svg>"_s;
	card->setProperty("content", unsafeSvg);
	QTRY_VERIFY_WITH_TIMEOUT(errorBanner->isVisible(), AsyncWaitTimeoutMs);
	QVERIFY(!card->property("showSvgDiagram").toBool());
	QVERIFY(viewport->isVisible());
	QQuickItem* errorText = findChildByName(card, u"codeCardErrorText"_s);
	QVERIFY(errorText);
	QCOMPARE(errorText->property("text").toString(), u"SVG preview unavailable"_s);
	QVERIFY(!errorText->property("text").toString().contains(u"secret"_s));
	QVERIFY(!firstTrialUrl.isEmpty());
	QVERIFY(!mermaidService.renderer().isEngineActive());
}

void TestToolBlock::svgLightboxKeepsBackdropAndRedraws()
{
	refgui::mermaid::MermaidService mermaidService;
	QQmlEngine engine;
	engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
	engine.addImageProvider(u"mermaid"_s, new refgui::mermaid::MermaidImageProvider(&mermaidService));
	engine.rootContext()->setContextProperty(u"Mermaid"_s, &mermaidService);

	QQmlComponent cardComp(&engine, QUrl(u"qrc:/qt/qml/RefGui/CodeCard.qml"_s));
	QVERIFY2(cardComp.isReady(), qPrintable(cardComp.errorString()));
	QQmlComponent lbComp(&engine, QUrl(u"qrc:/qt/qml/RefGui/Lightbox.qml"_s));
	QVERIFY2(lbComp.isReady(), qPrintable(lbComp.errorString()));

	QQuickWindow window;
	window.resize(WindowWidth, WindowHeight);
	window.show();
	QVERIFY(QTest::qWaitForWindowExposed(&window));

	constexpr int AsyncWaitTimeoutMs = 5000;
	const QString validSvg = u"<svg viewBox=\"0 0 200 100\"><rect x=\"10\" y=\"10\" width=\"180\" height=\"80\" fill=\"#325aaf\"/></svg>"_s;
	std::unique_ptr<QObject> cardObj(cardComp.createWithInitialProperties({
		{u"language"_s, u"svg"_s},
		{u"streaming"_s, false},
		{u"fenceClosed"_s, true},
		{u"content"_s, validSvg},
	}));
	QVERIFY2(cardObj, qPrintable(cardComp.errorString()));
	auto* card = qobject_cast<QQuickItem*>(cardObj.get());
	QVERIFY(card);
	card->setParentItem(window.contentItem());
	card->setWidth(500.0);
	QTRY_VERIFY_WITH_TIMEOUT(card->property("showSvgDiagram").toBool(), AsyncWaitTimeoutMs);

	// Force light backdrop on card, then open Lightbox with card's payload.
	card->setProperty("svgDarkOverride", false);
	QCOMPARE(card->property("svgBackdropName").toString(), u"light"_s);

	std::unique_ptr<QObject> lbObj(lbComp.create());
	QVERIFY2(lbObj, qPrintable(lbComp.errorString()));
	auto* lightbox = qobject_cast<QQuickItem*>(lbObj.get());
	QVERIFY(lightbox);
	lightbox->setParentItem(window.contentItem());
	lightbox->setSize(QSizeF(WindowWidth, WindowHeight));

	const QVariantMap payload{
		{u"sourceUrl"_s, card->property("diagramUrl").toString()},
		{u"name"_s, u"svg"_s},
		{u"mime"_s, u"image/svg+xml"_s},
		{u"size"_s, 0},
		{u"svgBackdrop"_s, card->property("svgBackdropName").toString()},
	};
	QVERIFY(QMetaObject::invokeMethod(lightbox, "open", Q_ARG(QVariant, u"s1"_s), Q_ARG(QVariant, payload), Q_ARG(QVariant, QVariantList{payload})));

	QQuickItem* svgItem = findChildByName(lightbox, u"lightboxMermaidSvg"_s);
	QQuickItem* backdropRect = findChildByName(lightbox, u"lightboxSvgBackdrop"_s);
	QVERIFY(svgItem);
	QVERIFY(backdropRect);
	QTRY_VERIFY_WITH_TIMEOUT(svgItem->property("ready").toBool(), AsyncWaitTimeoutMs);
	QTRY_VERIFY_WITH_TIMEOUT(svgItem->property("rasterGeneration").toInt() >= 1, AsyncWaitTimeoutMs);
	QTRY_VERIFY_WITH_TIMEOUT(backdropRect->isVisible(), AsyncWaitTimeoutMs);
	QCOMPARE(backdropRect->property("color").value<QColor>(), QColor(u"#fafaf9"_s));

	const int genBeforeZoom = svgItem->property("rasterGeneration").toInt();
	QVERIFY(QMetaObject::invokeMethod(lightbox, "setZoom", Q_ARG(QVariant, 2.0)));
	QTRY_VERIFY_WITH_TIMEOUT(svgItem->property("rasterGeneration").toInt() > genBeforeZoom, AsyncWaitTimeoutMs);

	// Invalid SVG URL in Lightbox emits loadFailed and closes automatically instead of staying blank.
	const QString badUrl = mermaidService.urlForSvg(u"<svg viewBox=\"0 0 10 10\"><script>bad()</script></svg>"_s, 1.0);
	const QVariantMap badPayload{
		{u"sourceUrl"_s, badUrl},
		{u"name"_s, u"svg"_s},
		{u"mime"_s, u"image/svg+xml"_s},
		{u"size"_s, 0},
		{u"svgBackdrop"_s, u"dark"_s},
	};
	QVERIFY(QMetaObject::invokeMethod(lightbox, "open", Q_ARG(QVariant, u"s1"_s), Q_ARG(QVariant, badPayload), Q_ARG(QVariant, QVariantList{badPayload})));
	QTRY_VERIFY_WITH_TIMEOUT(!lightbox->property("shown").toBool(), AsyncWaitTimeoutMs);
}

QTEST_MAIN(TestToolBlock)
#include "tst_tool_block.moc"
