package game.zombiebox.mobile

import android.app.Application
import com.facebook.react.PackageList
import com.facebook.react.ReactApplication
import com.facebook.react.ReactHost
import com.facebook.react.ReactNativeApplicationEntryPoint.loadReactNative
import com.facebook.react.defaults.DefaultReactHost.getDefaultReactHost

class MainApplication : Application(), ReactApplication {
    override val reactHost: ReactHost by lazy {
        getDefaultReactHost(
            context = applicationContext,
            packageList = PackageList(this).packages.apply { add(ZombieboxPackage()) },
        )
    }

    override fun onCreate() {
        super.onCreate()
        // Start decoding the recorded SFX at process launch instead of on the
        // first shot after the county surface mounts.
        AudioHapticsEngine.getInstance(this)
        loadReactNative(this)
    }
}
