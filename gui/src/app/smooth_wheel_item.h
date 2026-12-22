#pragma once

#include <QEvent>
#include <QPointer>
#include <QQuickItem>
#include <QWheelEvent>
#include <QtQmlIntegration>

#include <utility>

// Base item for SmoothScroller: exposes QQuickItem::stackBefore() to QML, conditionally
// accepts/ignores QWheelEvent in wheelEvent() when WheelHandler runs non-blocking for
// propagateAtBounds, and filters wheel events before the target Flickable can run stale
// touchpad drag handling.
class SmoothWheelItem : public QQuickItem
{
	Q_OBJECT
	QML_ELEMENT
	Q_PROPERTY(bool allowTargetHorizontalWheel READ allowTargetHorizontalWheel WRITE setAllowTargetHorizontalWheel NOTIFY allowTargetHorizontalWheelChanged)

public:
	explicit SmoothWheelItem(QQuickItem* parent = nullptr)
		: QQuickItem(parent)
	{
	}

	~SmoothWheelItem() override
	{
		if(m_filterTarget != nullptr)
		{
			m_filterTarget->removeEventFilter(this);
		}
	}

	bool allowTargetHorizontalWheel() const
	{
		return m_allowTargetHorizontalWheel;
	}

	void setAllowTargetHorizontalWheel(bool allow)
	{
		if(m_allowTargetHorizontalWheel == allow)
		{
			return;
		}
		m_allowTargetHorizontalWheel = allow;
		emit allowTargetHorizontalWheelChanged();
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

	Q_INVOKABLE void setSkipTargetWheel(bool skip)
	{
		m_skipTargetWheel = skip;
	}

	Q_INVOKABLE void setWheelFilterTarget(QQuickItem* target)
	{
		if(m_filterTarget.data() == target)
		{
			return;
		}
		if(m_filterTarget != nullptr)
		{
			m_filterTarget->removeEventFilter(this);
		}
		m_filterTarget = target;
		if(m_filterTarget != nullptr)
		{
			m_filterTarget->installEventFilter(this);
		}
	}

signals:
	void allowTargetHorizontalWheelChanged();

protected:
	void wheelEvent(QWheelEvent* event) override
	{
		if(std::exchange(m_consumeCurrentWheel, false))
		{
			m_skipTargetWheel = false;
			event->accept();
			return;
		}
		event->ignore();
	}

	bool eventFilter(QObject* watched, QEvent* event) override
	{
		if(watched == m_filterTarget.data() && event->type() == QEvent::Wheel && isEnabled())
		{
			const bool skip = std::exchange(m_skipTargetWheel, false);
			auto* wheel = static_cast<QWheelEvent*>(event);
			const bool hasHorizontalDelta = wheel->pixelDelta().x() != 0 || wheel->angleDelta().x() != 0;
			if(skip || !m_allowTargetHorizontalWheel || !hasHorizontalDelta)
			{
				// Ignore without delivering to Flickable so QQuickDeliveryAgent continues to ancestors.
				wheel->ignore();
				return true;
			}
		}
		return QQuickItem::eventFilter(watched, event);
	}

private:
	bool m_consumeCurrentWheel = false;
	bool m_skipTargetWheel = false;
	bool m_allowTargetHorizontalWheel = false;
	QPointer<QQuickItem> m_filterTarget;
};
