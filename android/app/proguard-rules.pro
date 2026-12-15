# Room makes each database with Class.forName("<name>_Impl").newInstance(). Room 2.6.1 keeps only the class
# (-keep class * extends androidx.room.RoomDatabase), and the R8 of AGP 9 then removes the no-argument constructor:
# WorkManager failed at app start with NoSuchMethodException WorkDatabase_Impl.<init>.
-keep class * extends androidx.room.RoomDatabase { <init>(); }
