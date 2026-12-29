#include "echo.h"

int main()
{
    ExpectedInput e;
    const auto now = std::chrono::steady_clock::now();
    if (e.consume(true, 2, 272, 1, 0, now) || !e.arm(2, 272, 1, 0, now) || e.arm(2, 272, 1, 0, now)
        || e.consume(false, 2, 272, 1, 0, now))
        return 1;
    if (!e.arm(2, 272, 1, 0, now) || e.consume(true, 2, 273, 1, 0, now))
        return 2;
    if (!e.arm(1, 12, 18, 1, now) || !e.consume(true, 1, 12, 18, 1, now) || !e.delivered(1) || e.delivered(2)
        || e.consume(true, 1, 12, 18, 1, now))
        return 3;
    if (!e.arm(4, 30, 1, 2, now) || e.consume(true, 4, 30, 1, 2, now + std::chrono::seconds(1)))
        return 4;
    if (!e.arm(3, 0, -1, 2, now) || e.consume(true, 3, 0, -1, 3, now))
        return 5;
}
