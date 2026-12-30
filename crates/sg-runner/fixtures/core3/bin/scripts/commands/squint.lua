-- An invented command for tests.
SquintCommand = {
        name = "squint",

	strain = 5,
	drift = -0.25,
	limbs = { LEFT, RIGHT },
	spamKey = "squint",
	range = -1
}

AddCommand(SquintCommand)
