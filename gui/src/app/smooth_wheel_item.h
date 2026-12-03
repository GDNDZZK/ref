#pragma once

#include <QQuickItem>
#include <QWheelEvent>
#include <QtQmlIntegration>

#include <utility>

// Base item for SmoothScroller: exposes QQuickItem::stackBefore() to QML and conditionally
// accepts/ignores QWheelEvent in wheelEvent() when WheelHandler runs non-blocking for
// propagateAtBounds.
class SmoothWheelItem : public QQuickItem
{
	Q_OBJECT
	QML_ELEMENT

public:
	explicit SmoothWheelItem(QQuickItem* parent = nullptr)
		: QQuickItem(parent)
	{
	}

	Q_INVOKABLE void stackBeforeItem(QQuickItem* sibling)
	{
		if(sibling != nullptr && sibling != this
		   && parentItem() != nullptr && parentItem() == sibling->parentItem())
		{
			stackBefore(sibling);
		}
	}

	Q_INVOKABLE void setConsumeCurrentWheel(bool consume)
	{
		m_consumeCurrentWheel = consume;
	}

protected:
	void wheelEvent(QWheelEvent* event) override
	{
		if(std::exchange(m_consumeCurrentWheel, false))
		{
			event->accept();
			return;
		}
		event->ignore();
	}

private:
	bool m_consumeCurrentWheel = false;
};
