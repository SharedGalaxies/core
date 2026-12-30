#pragma once

// Invented for tests: each state is one bit.
class CreatureState {
public:
	enum {
		NOTHING    = 0x00,
		DAZZLED    = 0x20,
		LANTERNLIT = 0x200, // glows a little
		FARSIGHTED = 0x100000000,
	};
};
