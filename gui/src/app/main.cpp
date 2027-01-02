// Adapted from an early version of LightBlueCube/qutie
#include "app/app_translator.h"
#include "app/chat_image_provider.h"
#include "app/chat_session.h"
#include "app/image_export.h"
#include "app/local_only_network.h"
#include "app/notification_center_type.h"
#include "app/workspace.h"
#include "cli/command_line.h"
#include "client/launcher.h"
#include "icons/app_icon.h"
#include "icons/icon_provider.h"
#include "notify/notifier.h"
#include "mermaid/mermaid_image_provider.h"
#include "math/math_image_provider.h"
#include "workspace/settings.h"
#include "workspace/state_paths.h"

#include <QByteArray>
#include <QDir>
#include <QEvent>
#include <QGuiApplication>
#include <QLocale>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickStyle>
#include <QScopeGuard>
#include <QWindow>
#include <QTextStream>
#include <QTimer>

#ifdef Q_OS_WIN
#include "install_gate.h"
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#endif

#include <chrono>
#include <cstdlib>

using namespace Qt::StringLiterals;
using namespace std::chrono_literals;

namespace
{

#ifdef Q_OS_WIN
bool enterProduct()
{
	if(refgui::install::allowed(refgui::install::enter()))
	{
		return true;
	}
	MessageBoxW(nullptr, L"ref is busy or its installation could not be verified. "
	                     L"Try again later. If this persists, check your installation.",
	            L"ref-gui", MB_OK | MB_ICONERROR);
	return false;
}
#endif

// How long --smoke waits for the session to open; the backend may have to start first.
constexpr std::chrono::milliseconds SmokeTimeout = 30s;
// After the session opened, the window gets this long to create its rows, so that QML
// warnings about them show up on stderr before the program exits.
constexpr std::chrono::milliseconds SmokeSettle = 400ms;

constexpr double UiScaleEpsilon = 1e-6;

void applyStartupUiScale(const QString& settingsPath)
{
	using refgui::client::launcher::ScaleFactorEnvVar;

	const double startupUiScale = refgui::workspace::Settings::readUiScaleOnly(settingsPath);
	if(qAbs(startupUiScale - refgui::workspace::Settings::DefaultUiScale) <= UiScaleEpsilon)
	{
		qunsetenv(ScaleFactorEnvVar);
		return;
	}

	qputenv(ScaleFactorEnvVar, QByteArray::number(startupUiScale, 'g', 6));
}

void print(QTextStream& stream, const QString& text)
{
	stream << text;
	stream.flush();
}

// For --smoke: ends the program as soon as the session is open, or the backend cannot be
// reached or has no such session.
void exitWhenOpened(Workspace& workspace)
{
	QObject::connect(&workspace, &Workspace::opened, &workspace, [](const QString& sessionId) {
		QTextStream out(stdout);
		print(out, sessionId.isEmpty() ? u"ready\n"_s : u"attached %1\n"_s.arg(sessionId));
		QTimer::singleShot(SmokeSettle, [] { QCoreApplication::exit(EXIT_SUCCESS); });
	});
	QObject::connect(&workspace, &Workspace::openFailed, &workspace, [](const QString& reason) {
		QTextStream err(stderr);
		print(err, u"ref-gui: %1\n"_s.arg(reason));
		QCoreApplication::exit(EXIT_FAILURE);
	});
	QObject::connect(&workspace, &Workspace::connectionChanged, &workspace, [&workspace] {
		if(workspace.connection().state() != refgui::workspace::Connection::State::Disconnected)
		{
			return;
		}
		QTextStream err(stderr);
		print(err, u"ref-gui: %1\n"_s.arg(workspace.connectionText()));
		QCoreApplication::exit(EXIT_FAILURE);
	});
	QTimer::singleShot(SmokeTimeout, &workspace, [] {
		QTextStream err(stderr);
		print(err, u"ref-gui: no session after %1 s\n"_s.arg(std::chrono::duration_cast<std::chrono::seconds>(SmokeTimeout).count()));
		QCoreApplication::exit(EXIT_FAILURE);
	});
}

// Tells the backend where the user looks and which kinds the settings want, and opens the
// session a notification was clicked for.
void connectNotifications(Workspace& workspace, refgui::notify::NotificationCenter& notifications)
{
	const auto reportFocus = [&] { notifications.setFocus(workspace.isWindowActive(), workspace.visibleSessionIds()); };
	QObject::connect(&workspace, &Workspace::windowActiveChanged, &notifications, reportFocus);
	QObject::connect(&workspace, &Workspace::visibleSessionIdsChanged, &notifications, reportFocus);
	reportFocus();

	const auto reportKinds = [&] { notifications.setKinds(workspace.settings()->notifyKinds()); };
	QObject::connect(workspace.settings(), &refgui::workspace::Settings::notifyKindsChanged, &notifications, reportKinds);
	reportKinds();

	QObject::connect(&notifications, &refgui::notify::NotificationCenter::sessionRequested, &workspace, &Workspace::activateFromNotification);
}

} // namespace

int main(int argc, char* argv[])
{
#ifdef Q_OS_WIN
	if(!enterProduct())
	{
		return EXIT_FAILURE;
	}
#endif
	const QString settingsPath = refgui::workspace::stateFilePath(u"gui.json"_s);
	applyStartupUiScale(settingsPath);

	QGuiApplication app(argc, argv);
	QQuickStyle::setStyle(u"Basic"_s); // the same look on every platform
	QGuiApplication::setApplicationName(u"ref-gui"_s);
	const QString version = QString::fromLatin1(REF_GUI_VERSION);
	QGuiApplication::setApplicationVersion(version);
	QGuiApplication::setDesktopFileName(u"ref-gui"_s); // ties the window to the desktop entry
#if !defined(Q_OS_WIN) && !defined(Q_OS_MACOS)
	// X11 title bars and many taskbars show the window's own icon (_NET_WM_ICON), not the desktop
	// entry's. Windows takes the window icon from ref-gui.exe (IDI_ICON1); on macOS this call
	// would replace ref.icns in the Dock.
	QGuiApplication::setWindowIcon(refgui::icons::appIcon());
#endif

	const refgui::cli::ParseResult parsed = refgui::cli::parseCommandLine(QCoreApplication::arguments(), QDir::currentPath(), version);
	if(const auto* exit = std::get_if<refgui::cli::Exit>(&parsed))
	{
		QTextStream stream(exit->code == EXIT_SUCCESS ? stdout : stderr);
		print(stream, exit->text);
		return exit->code;
	}

	const auto& options = std::get<refgui::cli::LaunchOptions>(parsed);
	QTextStream err(stderr);
	for(const QString& warning : options.warnings)
	{
		print(err, u"ref-gui: %1\n"_s.arg(warning));
	}

	int exitCode = EXIT_FAILURE;
	{
		// Outlives the engine, whose window refers to it.
		Workspace workspace(options, settingsPath);
		Workspace::setInstance(&workspace);
		const auto resetWorkspace = qScopeGuard([] { Workspace::setInstance(nullptr); });

		// The interface follows the language setting; English is the fallback.
		AppTranslator translator;
		translator.setLanguage(workspace.settings()->language());

		if(options.smoke)
		{
			exitWhenOpened(workspace);
		}

		// Tells the backend where the user looks and shows what it sends. The settings supply the kinds.
		refgui::notify::NotificationCenter notifications(workspace.connection().backend(), refgui::notify::createPlatformNotifier());
		NotificationCenterForeign::instance = &notifications;
		const auto resetNotifications = qScopeGuard([] { NotificationCenterForeign::instance = nullptr; });
		connectNotifications(workspace, notifications);

		// Outlives the engine, which asks it for its network access and Mermaid rendering.
		LocalOnlyNetworkAccessManagerFactory networkFactory;
		refgui::mermaid::MermaidService mermaidService;
		refgui::math::MathService mathService;
		QQmlApplicationEngine engine;
		engine.setNetworkAccessManagerFactory(&networkFactory);
		QObject::connect(&engine, &QQmlApplicationEngine::objectCreationFailed, &app, [] { QCoreApplication::exit(EXIT_FAILURE); }, Qt::QueuedConnection);

		engine.addImageProvider(u"icons"_s, new refgui::icons::IconProvider);
		engine.addImageProvider(u"mermaid"_s, new refgui::mermaid::MermaidImageProvider(&mermaidService));
		engine.rootContext()->setContextProperty(u"Mermaid"_s, &mermaidService);
		engine.addImageProvider(u"math"_s, new refgui::math::MathImageProvider(&mathService));
		engine.rootContext()->setContextProperty(u"MathRenderer"_s, &mathService);
		auto* chatImages = new ChatImageProvider([&workspace](const QString& sessionId) { return workspace.session(sessionId); });
		engine.addImageProvider(u"chatimage"_s, chatImages);
		ImageExport imageExport(workspace, *chatImages, mermaidService);
		engine.rootContext()->setContextProperty(u"ImageExport"_s, &imageExport);
		QObject::connect(&workspace, &Workspace::sessionMessagesEvicted, chatImages->cacheHost(),
		                 [chatImages](const QString& sessionId, const QStringList& ids) { chatImages->evictMessages(sessionId, ids); });
		QObject::connect(&workspace, &Workspace::sessionPreviewPartsEvicted, chatImages->cacheHost(),
		                 [chatImages](const QString& sid, const QStringList& parts) { chatImages->evictPreviews(sid, parts); });
		QObject::connect(&workspace, &Workspace::clearPreviewsRequested, chatImages->cacheHost(),
		                 [chatImages](const QString& sid) { chatImages->evictPreviews(sid); });
		QObject::connect(&workspace, &Workspace::sessionDropped, chatImages->cacheHost(),
		                 [chatImages](ChatSession* session) {
			                 if(session != nullptr)
			                 {
				                 chatImages->evictSession(session->sessionId());
			                 }
		                 });
		QObject::connect(&workspace, &Workspace::clearImageCacheRequested, chatImages->cacheHost(),
		                 [chatImages] { chatImages->clearAll(); });
		QObject::connect(workspace.settings(), &refgui::workspace::Settings::languageChanged, &app, [&] {
			translator.setLanguage(workspace.settings()->language());
			engine.retranslate();
			workspace.retranslate();
		});

		engine.loadFromModule("RefGui", "Main");
		if(!engine.rootObjects().isEmpty())
		{
			notifications.setWindow(qobject_cast<QWindow*>(engine.rootObjects().first()));
		}

		exitCode = QGuiApplication::exec();
	}
	// Flush deleteLater() events queued during QQmlApplicationEngine teardown (e.g. QQuickCanvasItem contexts).
	QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
	return exitCode;
}
