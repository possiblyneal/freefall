// Read-only KWin 6.3 bridge. Never accepts input requests, reads typed
// characters, exports key codes, or changes the compositor's event flow.
#include <plugin.h>
#include <core/output.h>
#include <input_event.h>
#include <input_event_spy.h>
#include <wayland/seat.h>
#include <wayland_server.h>
#include <window.h>
#include <keyboard_input.h>
#include <xkb.h>
#include <xkbcommon/xkbcommon.h>
#include <workspace.h>
#include <QDBusConnectionInterface>
#include <QDBusContext>
#include <QDBusMessage>
#include <QFileInfo>

using namespace KWin;

class Guard final : public Plugin, public InputEventSpy, protected QDBusContext {
    Q_OBJECT
    Q_CLASSINFO("D-Bus Interface", "ai.freefall.Guard")
    quint64 activity = 0;
    quint64 stop = 0;
    quint64 generation = 0;
    std::chrono::microseconds escape { 0 };
    bool armed = false;
    quint64 escapeCount = 0;
    quint64 decision = 0;
    qint64 pressed = 0;
    qint64 released = 0;
    static bool controls(Window* w)
    {
        return w && w->isShown() && w->caption() == QStringLiteral("Freefall Controls") && w->opacity() >= 0.5
            && input()->findToplevel(w->frameGeometry().center()) == w;
    }
    static bool genuine(InputDevice* device) { return device && device->inherits("KWin::LibInput::Device"); }
    bool authorized() const
    {
        if (!calledFromDBus() || !waylandServer() || waylandServer()->isScreenLocked())
            return false;
        const auto pid = connection().interface()->servicePid(message().service());
        return pid.isValid() && pid.value()
            && QFileInfo(QString("/proc/%1/exe").arg(pid.value())).symLinkTarget() == FREEFALL_CLIENT;
    }

    static bool physical(InputDevice* device)
    {
        // Only the compositor's virtual portal device is exempt. Unknown
        // origins (including a null device) always interrupt.
        return !device || !device->inherits("KWin::FakeInputDevice");
    }

public:
    Guard()
    {
        connect(workspace(), &Workspace::windowActivated, this, [this] { ++generation; });
        input()->installInputEventSpy(this);
        QDBusConnection::sessionBus().registerObject(
            "/FreefallGuard", this, QDBusConnection::ExportScriptableSlots);
    }
    void pointerMotion(PointerMotionEvent* e) override { activity += physical(e->device); }
    void pointerButton(PointerButtonEvent* e) override
    {
        activity += physical(e->device);
        released = 0;
        auto* w = input()->findToplevel(e->position);
        if (!genuine(e->device) || e->button != Qt::LeftButton || !controls(w)) {
            pressed = 0;
            return;
        }
        if (e->state == PointerButtonState::Pressed) {
            pressed = w->pid();
        } else {
            if (pressed && w->pid() == pressed) {
                released = pressed;
                ++decision;
            }
            pressed = 0;
        }
    }
    void pointerAxis(PointerAxisEvent* e) override { activity += physical(e->device); }
    void touchDown(qint32, const QPointF&, std::chrono::microseconds) override { ++activity; }
    void touchMotion(qint32, const QPointF&, std::chrono::microseconds) override { ++activity; }
    void tabletToolAxisEvent(TabletEvent*) override { ++activity; }
    void tabletToolTipEvent(TabletEvent*) override { ++activity; }
    void keyboardKey(KeyboardKeyEvent* e) override
    {
        pressed = released = 0;
        if (!physical(e->device))
            return;
        ++activity;
        if (e->key != Qt::Key_Escape || e->state != KeyboardKeyState::Pressed)
            return;
        ++escapeCount;
        if (armed && e->timestamp >= escape && e->timestamp - escape <= std::chrono::seconds(1)) {
            ++stop;
            armed = false;
        } else {
            escape = e->timestamp;
            armed = true;
        }
    }

public Q_SLOTS:
    Q_SCRIPTABLE QStringList counters(uint parent)
    {
        if (!authorized())
            return {};
        return { QString::number(activity), QString::number(stop), QString::number(decision),
            QString::number(escapeCount), QString::number(parent && parent == released) };
    }

    // Return the layout, never the text to be typed. KDE 6.3's
    // NotifyKeyboardKeysym can silently substitute a different level.
    Q_SCRIPTABLE QStringList layout()
    {
        if (!authorized())
            return {};
        auto* keyboard = input()->keyboard()->xkb();
        if (!keyboard || !keyboard->keymap() || (keyboard->lockedModifiers() & ~Xkb::Num))
            return {};
        auto* map = keyboard->keymap();
        const auto group = keyboard->currentLayout();
        QStringList result;
        auto state = std::unique_ptr<xkb_state, decltype(&xkb_state_unref)>(xkb_state_new(map), xkb_state_unref);
        if (!state)
            return {};
        const auto shift = xkb_keymap_mod_get_index(map, XKB_MOD_NAME_SHIFT);
        if (shift >= 32)
            return {};
        for (unsigned level = 0; level < 2; ++level) {
            xkb_state_update_mask(state.get(), level << shift, 0, 0, 0, 0, group);
            for (unsigned key = 9; key <= 255; ++key) {
                const auto symbol = xkb_state_key_get_one_sym(state.get(), key);
                if (symbol != XKB_KEY_NoSymbol)
                    result << QString::number(symbol) << QString::number(key - 8) << QString::number(level);
            }
        }
        return result;
    }

    Q_SCRIPTABLE QStringList outputs()
    {
        if (!authorized())
            return {};
        QStringList boxes;
        for (auto* output : workspace()->outputs()) {
            if (!output->isEnabled())
                continue;
            auto r = output->geometry();
            boxes << QString::number(r.x()) << QString::number(r.y()) << QString::number(r.width())
                  << QString::number(r.height());
        }
        return boxes;
    }

    Q_SCRIPTABLE QStringList snapshot(double x, double y, uint kind)
    {
        if (!authorized())
            return {};
        auto* seat = waylandServer()->seat();
        auto* front = workspace()->activeWindow();
        if (!seat || !front || !front->surface() || seat->focusedKeyboardSurface() != front->surface())
            return {};
        const bool usePoint = kind == 1;
        if (kind == 2 && (input()->globalPointer() - QPointF(x, y)).manhattanLength() > 1)
            return {};
        auto* hit = input()->findToplevel(usePoint ? QPointF(x, y) : input()->globalPointer());
        if (!usePoint && hit && seat->focusedPointerSurface() != hit->surface())
            hit = nullptr;
        QStringList result { QString::number(activity), QString::number(stop),
            front->internalId().toString() + QString::number(generation),
            hit && hit->surface() ? hit->internalId().toString() + QString::number(generation) : QString(),
            QString::number(int(input()->keyboardModifiers())) };
        for (auto* w : workspace()->stackingOrder()) {
            if (!w->isShown() || !w->isOnCurrentDesktop() || !w->isOnCurrentActivity())
                continue;
            auto box = w->frameGeometry().toAlignedRect();
            const bool indicator = controls(w);
            result << w->internalId().toString() + QString::number(generation) << QString::number(w->pid())
                   << w->resourceClass() << w->desktopFileName() << QString::number(box.x())
                   << QString::number(box.y()) << QString::number(box.width()) << QString::number(box.height())
                   << QString::number(indicator);
        }
        return result;
    }
};

class Factory final : public PluginFactory {
    Q_OBJECT
    Q_PLUGIN_METADATA(IID PluginFactory_iid FILE "guard.json")
    Q_INTERFACES(KWin::PluginFactory)
public:
    std::unique_ptr<Plugin> create() const override { return std::make_unique<Guard>(); }
};
#include "guard.moc"
