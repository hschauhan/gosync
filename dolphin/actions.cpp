// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

// Files on demand in the right-click menu of Dolphin. It asks gosyncd what to
// offer, and tells it what was chosen.

#include "gosyncd.h"

#include <KAbstractFileItemActionPlugin>
#include <KFileItemListProperties>
#include <KPluginFactory>

#include <QAction>
#include <QElapsedTimer>
#include <QLocalSocket>
#include <QProcess>
#include <QWidget>

#include <optional>

// Dolphin stands still for so long, in milliseconds, if gosyncd does not answer.
constexpr int Patience = 150;
// After that it is not asked again for a while.
constexpr int Pause = 10 * 1000;

// Asks one thing.
static std::optional<QJsonValue> call(const QString &at,
                                      const QStringList &words,
                                      const QStringList &paths)
{
    QElapsedTimer t;
    t.start();
    const auto left = [&t] {
        return int(qMax<qint64>(0, Patience - t.elapsed()));
    };
    QLocalSocket to;
    const auto next = [&]() -> std::optional<QJsonObject> {
        while (!to.canReadLine()) {
            if (to.bytesAvailable() > Gosyncd::Longest
                || !to.waitForReadyRead(left())) {
                return {};
            }
        }
        return Gosyncd::read(to.readLine());
    };
    to.connectToServer(at);
    if (!to.waitForConnected(left())) {
        return {};
    }
    const auto hello = next();
    if (!hello || !Gosyncd::isGreeting(*hello)) {
        return {};
    }
    to.write(Gosyncd::question(words, paths));
    const auto answer = next();
    if (!answer || !answer->contains(QLatin1String("done"))) {
        return {};
    }
    return answer->value(QLatin1String("done"));
}

// `at`: the socket for the drive that offered it.
static void chosen(const QString &at, const QString &how,
                   const QStringList &paths)
{
    // The question is in the window of GoSync.
    if (call(at, {QStringLiteral("menu"), how}, paths)
        && how.startsWith(QLatin1String("ask-"))) {
        QProcess::startDetached(QStringLiteral("gosync"), {});
    }
}

class GoSyncActions : public KAbstractFileItemActionPlugin
{
    Q_OBJECT

public:
    GoSyncActions(QObject *parent, const QVariantList &)
        : KAbstractFileItemActionPlugin(parent)
    {
    }

    QList<QAction *> actions(const KFileItemListProperties &items,
                             QWidget *window) override
    {
        static QElapsedTimer silent;
        QStringList paths;
        const QList<QUrl> urls = items.urlList();
        for (const QUrl &u : urls) {
            if (!u.isLocalFile()) {
                return {};
            }
            paths << u.adjusted(QUrl::StripTrailingSlash).toLocalFile();
        }
        if (paths.isEmpty()
            || (silent.isValid() && !silent.hasExpired(Pause))) {
            return {};
        }
        QElapsedTimer t;
        t.start();
        // Files are never in the folders of both drives.
        QJsonArray all;
        QString at;
        const QStringList sockets = Gosyncd::sockets();
        for (const QString &s : sockets) {
            t.restart();
            const auto found = call(s, {QStringLiteral("menu")}, paths);
            const bool late = t.elapsed() >= Patience;
            all = found.value_or(QJsonValue()).toArray();
            at = s;
            if (late) {
                silent.start();
            }
            if (late || !all.isEmpty()) {
                break;
            }
        }
        QList<QAction *> out;
        for (const QJsonValue &v : all) {
            const QJsonObject e = v.toObject();
            const QString how = e.value(QLatin1String("how")).toString();
            QString text = e.value(QLatin1String("text")).toString();
            if (how.isEmpty() || text.isEmpty() || out.size() == 5) {
                continue;
            }
            // An "&" would mark a key.
            text.replace(QLatin1Char('&'), QLatin1String("&&"));
            auto *a = new QAction(text, window);
            if (how == QLatin1String("keep") || how == QLatin1String("unkeep")) {
                a->setCheckable(true);
                a->setChecked(e.value(QLatin1String("on")).toBool());
            }
            a->setEnabled(!e.value(QLatin1String("off")).toBool());
            connect(a, &QAction::triggered, this,
                    [at, how, paths] { chosen(at, how, paths); });
            out << a;
        }
        return out;
    }
};

K_PLUGIN_CLASS_WITH_JSON(GoSyncActions, "actions.json")

#include "actions.moc"
