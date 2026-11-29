package app.tamma.companion

import android.app.Application
import app.tamma.companion.notify.NotificationChannels

class TammaApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        NotificationChannels.ensure(this)
    }
}
