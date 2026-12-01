# Keep JNI native entry points and callbacks
-keep class labs.ozma.android.ffi.** { *; }
-keepattributes Signature,InnerClasses,EnclosingMethod

# WireGuard GoBackend tunnel
-dontwarn com.wireguard.**
-keep class com.wireguard.** { *; }
