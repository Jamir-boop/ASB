# AGP 9 sets android.r8.strictFullModeForKeepRules=true: a plain `-keep class A` no longer keeps A's no-argument
# constructor. Room 2.6.1 (from WorkManager 2.10.2) keeps its databases only with `-keep class * extends
# androidx.room.RoomDatabase`, and Room makes each database with reflection (getDeclaredConstructor of "<name>_Impl").
# Without this rule R8 removed WorkDatabase_Impl.<init>(), and the release app crashed at start
# (NoSuchMethodException WorkDatabase_Impl.<init>). The verifyReleaseConstructors task checks the result.
-keep class * extends androidx.room.RoomDatabase { <init>(); }
