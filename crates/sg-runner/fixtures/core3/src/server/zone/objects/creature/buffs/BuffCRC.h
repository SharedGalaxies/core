#pragma once

// Invented for tests: names with the numbers that clients know them by.
class BuffCRC {
public:
	enum {
		MEDIC_STEADY_HAND = 0x7A3B19C4, // not computed from the name
		MEDIC_SHORT       = 0x3C5F1
	};

	enum {
		TRADE_BUFF_LAMP_OIL = 0x8CDFF3B2,
		TRADE_BUFF_WICK_TRIM = 0x81C7F175,
		TRADE_BUFF_GLASS_POLISH = 0x4FE15C28
	};
};
