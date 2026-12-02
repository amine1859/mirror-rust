import android.app.UiAutomation;
import android.graphics.Rect;
import android.os.SystemClock;
import android.view.accessibility.AccessibilityNodeInfo;
import java.lang.reflect.Method;

/** Reads Android System UI metadata without waiting for the accessibility tree to go idle. */
public final class ContinuumKeypadProbe {
    private static final String SYSTEM_UI = "com.android.systemui";
    private static final String ID_PREFIX = SYSTEM_UI + ":id/";

    public static void main(String[] args) throws Exception {
        Class<?> type = Class.forName("com.android.uiautomator.core.UiAutomationShellWrapper");
        Object shell = type.getConstructor().newInstance();
        Method disconnect = type.getMethod("disconnect");
        type.getMethod("connect").invoke(shell);
        try {
            UiAutomation automation = (UiAutomation) type.getMethod("getUiAutomation").invoke(shell);
            System.out.println(inspect(automation));
        } finally {
            disconnect.invoke(shell);
        }
    }

    private static String inspect(UiAutomation automation) {
        long deadline = SystemClock.uptimeMillis() + 1400;
        String result = "";
        do {
            AccessibilityNodeInfo root = automation.getRootInActiveWindow();
            if (root != null) {
                StringBuilder xml = new StringBuilder("<hierarchy>");
                boolean pinField = appendNode(xml, root, true);
                xml.append("</hierarchy>");
                result = xml.toString();
                if (pinField || !SYSTEM_UI.contentEquals(root.getPackageName() == null ? "" : root.getPackageName())) {
                    return result;
                }
            }
            SystemClock.sleep(100);
        } while (SystemClock.uptimeMillis() < deadline);
        return result;
    }

    private static boolean appendNode(StringBuilder xml, AccessibilityNodeInfo node, boolean root) {
        boolean systemUi = node.getPackageName() != null && SYSTEM_UI.contentEquals(node.getPackageName());
        String id = systemUi ? node.getViewIdResourceName() : null;
        boolean pin = (ID_PREFIX + "pinEntry").equals(id);
        if (root || (id != null && id.startsWith(ID_PREFIX))) {
            xml.append("<node package=\"").append(systemUi ? SYSTEM_UI : "").append('"');
            if (id != null && id.startsWith(ID_PREFIX) && id.matches("[A-Za-z0-9_.:/]+")) {
                xml.append(" resource-id=\"").append(id).append('"');
            }
            if (root) {
                Rect bounds = new Rect();
                node.getBoundsInScreen(bounds);
                xml.append(" bounds=\"").append(bounds.toShortString()).append('"');
            }
            xml.append(" enabled=\"").append(node.isEnabled()).append('"');
            if (pin) {
                xml.append(" password=\"").append(node.isPassword()).append('"');
                CharSequence fieldClass = node.getClassName();
                if (fieldClass != null && ("android.widget.EditText".contentEquals(fieldClass)
                        || "com.android.keyguard.PasswordTextView".contentEquals(fieldClass))) {
                    xml.append(" class=\"").append(fieldClass).append('"');
                }
                appendPinState(xml, node.getText());
            }
            xml.append("/>");
        }
        if (systemUi) {
            for (int index = 0; index < node.getChildCount(); index++) {
                AccessibilityNodeInfo child = node.getChild(index);
                if (child != null) {
                    pin |= appendNode(xml, child, false);
                }
            }
        }
        return pin;
    }

    private static void appendPinState(StringBuilder xml, CharSequence value) {
        if (value == null) {
            return;
        }
        xml.append(" text=\"");
        boolean masked = value.length() <= 16;
        for (int i = 0; masked && i < value.length(); i++) {
            masked = value.charAt(i) == '\u2022';
        }
        xml.append(masked ? value : "occupied");
        xml.append('"');
    }
}
