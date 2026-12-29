#pragma once

#include <QCoroTask>
#include <QEventLoop>
#include <QTimer>
#include <QtTest>

#include <chrono>
#include <memory>
#include <optional>
#include <utility>

namespace refgui::test
{

constexpr std::chrono::milliseconds AwaitTimeout{5000};

namespace detail
{

template<typename T>
std::optional<T> awaitResult(QCoro::Task<T> task, std::chrono::milliseconds limit)
{
	struct WaitState
	{
		std::optional<T> result;
		QEventLoop loop;
	};
	const auto state = std::make_shared<WaitState>();
	QTimer timeout;
	timeout.setSingleShot(true);
	QObject::connect(&timeout, &QTimer::timeout, &state->loop, &QEventLoop::quit);

	// Timing out ends this wait, not the request. Only lock the target after resuming.
	[](QCoro::Task<T> awaited, std::weak_ptr<WaitState> target) -> QCoro::Task<> {
		auto value = co_await awaited;
		if(auto active = target.lock())
		{
			active->result.emplace(std::move(value));
			active->loop.quit();
		}
	}(std::move(task), state);

	if(!state->result)
	{
		timeout.start(limit);
		state->loop.exec();
	}
	return std::move(state->result);
}

} // namespace detail

// Runs the event loop until `task` is done and returns its result. Fails the test
// when it takes longer than AwaitTimeout.
template<typename T>
std::optional<T> await(QCoro::Task<T> task)
{
	auto result = detail::awaitResult(std::move(task), AwaitTimeout);
	if(!result)
	{
		QTest::qFail("coroutine did not finish in time", __FILE__, __LINE__);
	}
	return result;
}

} // namespace refgui::test
