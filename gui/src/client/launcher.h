#pragma once

#include "client/endpoint.h"
#include "client/result.h"
#include "client/stop_source.h"

#include <QCoroTask>
#include <QProcessEnvironment>
#include <QString>

#include <chrono>
#include <expected>
#include <functional>
#include <variant>

// Finding, starting and connecting to ref-server. The same procedure as the TUI's
// (crates/client), so all frontends share one backend:
//
//   Auto      instance files ──> live backend ──> connect
//                  └ none ──> lock ──> start the ref-server next to us ──> wait for its instance file ──> connect
//   Explicit  url (+ token) ──> connect, never starts anything
namespace refgui::client::launcher
{

inline constexpr auto ScaleFactorEnvVar = "QT_SCALE_FACTOR";
inline constexpr auto ScaleBaseEnvVar = "REF_GUI_QT_SCALE_BASE";
// Non-empty marker stored in REF_GUI_QT_SCALE_BASE when QT_SCALE_FACTOR was originally unset or
// empty, because Windows _putenv_s() removes a variable when given an empty value.
inline constexpr auto ScaleBaseUnsetValue = "unset";

struct Auto
{
};
struct Explicit
{
	Endpoint endpoint;
};
using Target = std::variant<Auto, Explicit>;

// Tries to connect to `endpoint` within the timeout and, if that works, stays connected.
// A failed attempt says why.
using ConnectAttempt = Result<void>;
using TryConnect = std::function<QCoro::Task<ConnectAttempt>(const Endpoint&, std::chrono::milliseconds)>;

// Connects to `target` with `tryConnect` and returns the endpoint that worked, or why none did.
// `onStartingBackend` is called every few hundred milliseconds while a started backend boots.
// Once `stop` is requested the waiting ends and the result is a failure.
QCoro::Task<std::expected<Endpoint, QString>> connectTarget(Target target,
                                                            TryConnect tryConnect,
                                                            std::function<void()> onStartingBackend,
                                                            QString instancesDirectory,
                                                            StopSource& stop);

// The ref-server next to the running executable, else the one on PATH.
QString serverBinary();

// A free port in 10000-65535, found by binding it on loopback. Zero when none was found.
quint16 pickFreePort();

// Environment for a spawned ref-server, with ref-gui's startup QT_SCALE_FACTOR adjustment undone
// so the backend (and anything it launches, such as an updated ref-gui) sees the original scale.
QProcessEnvironment cleanServerEnvironment(QProcessEnvironment env = QProcessEnvironment::systemEnvironment());

} // namespace refgui::client::launcher
