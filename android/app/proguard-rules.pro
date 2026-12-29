-keepattributes *Annotation*,InnerClasses,Signature
-keepclassmembers class io.github.segfawlt.gravityzilla.wire.** { *; }
-keepnames class kotlinx.serialization.** { *; }

-keep,includedescriptorclasses @kotlinx.serialization.Serializable class io.github.segfawlt.gravityzilla.wire.** { *; }
-keepclassmembers class io.github.segfawlt.gravityzilla.wire.** {
    *** Companion;
}
-keepclasseswithmembers class io.github.segfawlt.gravityzilla.wire.** {
    kotlinx.serialization.KSerializer serializer(...);
}
-keep class io.github.segfawlt.gravityzilla.wire.**$Companion { *; }
-keep class io.github.segfawlt.gravityzilla.wire.**$$serializer { *; }
-keep class io.github.segfawlt.gravityzilla.wire.LaunchCwdActionSerializer { *; }
-keep class io.github.segfawlt.gravityzilla.wire.PatchTriageRequestSerializer { *; }
-keep class io.github.segfawlt.gravityzilla.wire.ProviderKindSerializer { *; }

-dontwarn okhttp3.internal.platform.**

