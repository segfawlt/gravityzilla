package io.github.segfawlt.gravityzilla.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.ProcessLifecycleOwner
import io.github.segfawlt.gravityzilla.app.ui.MainScaffold
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme

class MainActivity : ComponentActivity() {
    private val viewModel: AgyViewModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)

        setContent {
            val state by viewModel.uiState.collectAsState()

            DisposableEffect(Unit) {
                val processLifecycle = ProcessLifecycleOwner.get().lifecycle
                val observer = LifecycleEventObserver { _, event ->
                    when (event) {
                        Lifecycle.Event.ON_START,
                        Lifecycle.Event.ON_RESUME -> viewModel.coordinator.onForegroundChanged(true)
                        Lifecycle.Event.ON_STOP -> viewModel.coordinator.onForegroundChanged(false)
                        else -> Unit
                    }
                }
                processLifecycle.addObserver(observer)

                val connectivityManager = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
                var lastNetwork: Network? = null
                val networkCallback = object : ConnectivityManager.NetworkCallback() {
                    override fun onAvailable(network: Network) {
                        if (lastNetwork == null) {
                            lastNetwork = network
                            return
                        }
                        if (network != lastNetwork) {
                            lastNetwork = network
                            viewModel.coordinator.onNetworkChanged()
                        }
                    }
                }
                val callbackRegistered = connectivityManager?.let { cm ->
                    runCatching { cm.registerDefaultNetworkCallback(networkCallback) }.isSuccess
                } ?: false

                onDispose {
                    processLifecycle.removeObserver(observer)
                    if (callbackRegistered) {
                        runCatching { connectivityManager?.unregisterNetworkCallback(networkCallback) }
                    }
                }
            }

            OpenCodeTheme(
                theme = state.appTheme,
                appearance = state.appearanceColorScheme,
            ) {
                MainScaffold(
                    state = state,
                    coordinator = viewModel.coordinator,
                )
            }
        }
    }
}
