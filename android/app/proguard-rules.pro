# Keep JNI entry points invoked by libsuperapp_android.so
-keep class dev.superapp.v2.CoreBridge {
    native <methods>;
}

# Keep kotlinx.serialization DTOs, sealed commands, and generated serializers
-keepattributes *Annotation*, InnerClasses
-dontnote kotlinx.serialization.AnnotationsKt
-keepclassmembers class dev.superapp.v2.** {
    *** Companion;
}
-keepclasseswithmembers class dev.superapp.v2.** {
    kotlinx.serialization.KSerializer serializer(...);
}
-keep,includedescriptorclasses class dev.superapp.v2.**$$serializer { *; }
-keepclassmembers class dev.superapp.v2.** {
    *** write$Self*(...);
}
