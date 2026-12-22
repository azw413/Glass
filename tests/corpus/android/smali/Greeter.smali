.class public Lcom/example/Greeter;
.super Ljava/lang/Object;

.field private static message:Ljava/lang/String; = "hello from glass"

.method public constructor <init>()V
    .locals 0

    invoke-direct {p0}, Ljava/lang/Object;-><init>()V

    return-void
.end method

.method public static greet()Ljava/lang/String;
    .locals 1

    sget-object v0, Lcom/example/Greeter;->message:Ljava/lang/String;

    return-object v0
.end method

.method public static branch(I)I
    .locals 1

    if-eqz p0, :nonzero

    const/4 v0, 0x1

    return v0

    :nonzero
    add-int/lit8 v0, p0, 0x2

    return v0
.end method
