package io.handcash.mobile;

import android.os.Bundle;
import android.view.View;

import androidx.core.graphics.Insets;
import androidx.core.view.ViewCompat;
import androidx.core.view.WindowCompat;
import androidx.core.view.WindowInsetsCompat;

import com.google.androidgamesdk.GameActivity;

/**
 * Thin Android GameActivity host for the pure-Rust HandCash wallet (`handcash-mobile-app`
 * + `aeon-native`). Injects exact Capacitor-compatible storage paths (`getFilesDir()` and
 * `getNoBackupFilesDir()`) before native startup and forwards live safe-area + IME insets
 * into `aeon-native`.
 */
public class HandCashActivity extends GameActivity {
    static {
        System.loadLibrary("handcash_mobile_app");
    }

    private static native void nativeSetAppPaths(String filesDir, String noBackupDir);

    private static native void nativeOnResume();

    private static native void nativeSetViewportInsets(
            float safeTop,
            float safeRight,
            float safeBottom,
            float safeLeft,
            float imeBottom
    );

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        // Inject Capacitor-compatible app-private storage roots before GameActivity spawns android_main.
        nativeSetAppPaths(
                getFilesDir().getAbsolutePath(),
                getNoBackupFilesDir().getAbsolutePath()
        );
        super.onCreate(savedInstanceState);

        WindowCompat.setDecorFitsSystemWindows(getWindow(), false);
        final View decor = getWindow().getDecorView();
        ViewCompat.setOnApplyWindowInsetsListener(decor, (view, windowInsets) -> {
            float density = getResources().getDisplayMetrics().density;
            if (density <= 0f) {
                density = 1f;
            }
            Insets safe = windowInsets.getInsets(
                    WindowInsetsCompat.Type.systemBars() | WindowInsetsCompat.Type.displayCutout()
            );
            Insets ime = windowInsets.getInsets(WindowInsetsCompat.Type.ime());
            nativeSetViewportInsets(
                    safe.top / density,
                    safe.right / density,
                    safe.bottom / density,
                    safe.left / density,
                    ime.bottom / density
            );
            return windowInsets;
        });
        ViewCompat.requestApplyInsets(decor);
    }

    @Override
    protected void onResume() {
        super.onResume();
        nativeOnResume();
    }
}
