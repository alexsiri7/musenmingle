package net.interstellarai.musenmingle;

import android.app.Activity;
import android.app.AlertDialog;
import android.util.Log;
import com.google.android.play.core.appupdate.AppUpdateInfo;
import com.google.android.play.core.appupdate.AppUpdateManager;
import com.google.android.play.core.appupdate.AppUpdateManagerFactory;
import com.google.android.play.core.appupdate.AppUpdateOptions;
import com.google.android.play.core.install.InstallStateUpdatedListener;
import com.google.android.play.core.install.model.AppUpdateType;
import com.google.android.play.core.install.model.InstallStatus;
import com.google.android.play.core.install.model.UpdateAvailability;

/**
 * Offers the newer version of the app that Google Play has, which downloads
 * while the app stays in use, then asks to restart on it. Only an app that
 * Play installed gets one: for any other, Play answers with an error.
 */
class PlayUpdate {

    private static final String TAG = "PlayUpdate";

    // Per process: closing Play's question resumes the activity, which must not ask again.
    private static boolean offered = false;
    private static boolean restartDeclined = false;

    private final Activity activity;
    private final AppUpdateManager play;
    private final InstallStateUpdatedListener listener = state -> {
        if (state.installStatus() == InstallStatus.DOWNLOADED) askToRestart();
    };
    private AlertDialog question;

    PlayUpdate(Activity activity) {
        this.activity = activity;
        play = AppUpdateManagerFactory.create(activity.getApplicationContext());
    }

    void onResume() {
        play.registerListener(listener);
        play.getAppUpdateInfo()
            .addOnSuccessListener(info -> {
                if (info.installStatus() == InstallStatus.DOWNLOADED) {
                    askToRestart();
                } else if (
                    !offered &&
                    info.updateAvailability() == UpdateAvailability.UPDATE_AVAILABLE &&
                    info.isUpdateTypeAllowed(AppUpdateType.FLEXIBLE)
                ) {
                    offer(info);
                }
            })
            .addOnFailureListener(e -> Log.i(TAG, "Play has no answer about updates", e));
    }

    void onPause() {
        play.unregisterListener(listener);
    }

    void onDestroy() {
        if (question != null) question.dismiss();
    }

    private void offer(AppUpdateInfo info) {
        if (activity.isFinishing() || activity.isDestroyed()) return;
        offered = true;
        play.startUpdateFlow(info, activity, AppUpdateOptions.defaultOptions(AppUpdateType.FLEXIBLE)).addOnFailureListener(e ->
            Log.w(TAG, "Play did not offer the update", e)
        );
    }

    private void askToRestart() {
        if (restartDeclined || activity.isFinishing() || activity.isDestroyed()) return;
        if (question != null && question.isShowing()) return;
        question = new AlertDialog.Builder(activity)
            .setMessage(R.string.update_ready)
            .setPositiveButton(R.string.update_restart, (dialog, which) ->
                play.completeUpdate().addOnFailureListener(e -> Log.w(TAG, "The update was not installed", e))
            )
            .setNegativeButton(R.string.update_later, (dialog, which) -> restartDeclined = true)
            .setOnCancelListener(dialog -> restartDeclined = true)
            .show();
    }
}
