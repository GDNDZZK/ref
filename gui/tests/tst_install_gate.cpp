#include <QtTest>
#include "../src/app/install_gate.h"

class InstallGateTest : public QObject
{
	Q_OBJECT

private slots:
	void ownerV1()
	{
		using namespace refgui::install;
		// Header, installation ID, three body bytes, digest, unused space.
		const QByteArray id("000102030405060708090a0b0c0d0e0f");
		auto frame = QByteArray::fromHex("5245464f574e303101000000020000000300000000000000")
		             + QByteArray::fromHex(id) + QByteArray::fromHex("0300000000000000") + "abc";
		frame += QCryptographicHash::hash(frame, QCryptographicHash::Sha256);
		frame.resize(16 * 1024 * 1024);
		const auto ready = header(frame, id);
		QVERIFY(ready.has_value());
		QCOMPARE(ready->phase, 2u);
		QCOMPARE(ready->seq, quint64(3));
		QVERIFY(validPair(ready, Header{4, 3}));
		QVERIFY(!validPair(ready, Header{6, 2}));
		QVERIFY(!validPair(Header{4, 2}, ready));
		QVERIFY(!validPair(ready, std::nullopt));
		QVERIFY(!header(frame, QByteArray(32, '0')));
		frame[48] = 'x';
		QVERIFY(!header(frame, id));
		QVERIFY(!header(frame.left(48), id));
	}
};

QTEST_APPLESS_MAIN(InstallGateTest)
#include "tst_install_gate.moc"
