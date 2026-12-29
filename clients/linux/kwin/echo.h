#pragma once
#include <chrono>
#include <cmath>
#include <cstdint>

// The portal multiplexes several sessions on the same virtual device.
// Exempt at most one matching event within a short delivery interval.
class ExpectedInput {
    using Clock = std::chrono::steady_clock;
    Clock::time_point deadline {};
    unsigned kind = 0;
    double first = 0;
    double second = 0;
    std::uint64_t baseline = 0;
    bool seen = false;

public:
    bool arm(unsigned type, double a, double b, std::uint64_t activity, Clock::time_point now)
    {
        if (!type || (kind && now < deadline))
            return false;
        kind = type;
        first = a;
        second = b;
        baseline = activity;
        deadline = now + std::chrono::milliseconds(150);
        seen = false;
        return true;
    }

    bool consume(bool synthetic, unsigned type, double a, double b, std::uint64_t activity, Clock::time_point now)
    {
        if (!kind)
            return false;
        const double tolerance = type == 1 ? 1. / 256 : 0;
        seen = synthetic && kind == type && activity == baseline && now < deadline
            && std::abs(first - a) <= tolerance && std::abs(second - b) <= tolerance;
        kind = 0;
        first = second = 0;
        return seen;
    }

    bool delivered(std::uint64_t activity) const { return seen && baseline == activity; }
};
