# Kept apart from training. Written before the first training run.
C = """happy|had such a nice day
happy|feeling pretty fantastic honestly
happy|i'm doing really well
happy|my exam went great
happy|better than ever
happy|sunny and cheerful
happy|i'm not sad, i'm happy
excited|i'm so hyped for the weekend
excited|flying to japan tomorrow!!!
excited|we ship our first version today, can't wait
excited|super energetic
excited|i got accepted into college!!
calm|very relaxed right now
calm|drinking tea and listening to the rain
calm|quiet evening at home
calm|feeling at ease
calm|not stressed at all
love|so thankful for my wife
love|i think i'm falling in love
love|feeling grateful today
love|my kids gave me the sweetest card
tired|ugh i slept three hours
tired|so sleepy i could pass out
tired|i'm beat
tired|pretty worn down after this week
tired|not awake yet
tired|exhausted but happy
sad|i'm not doing great
sad|pretty down today
sad|i miss my dad so much
sad|my boyfriend broke up with me
sad|feeling really lonely
sad|not my best day
sad|i've been better
sad|my cat died yesterday
sad|i don't feel good about myself
stressed|so many deadlines
stressed|i'm freaking out about my test
stressed|worried sick about my mom
stressed|i have way too much going on
stressed|anxious about tomorrow
stressed|work is insane right now
angry|i'm really mad at my sister
angry|my boss makes me so angry
angry|super annoyed with this update
angry|everything is pissing me off
angry|frustrated with my code
focused|i need to get some work done
focused|writing an essay for school
focused|time to concentrate on my report
focused|ready to be productive
bored|i'm super bored
bored|there is nothing to do here
bored|feeling kinda silly
bored|bored at work
unwell|i've got a terrible headache
unwell|feeling sick to my stomach
unwell|i think i'm coming down with something
unwell|my throat is sore
okay|i'm okay
okay|doing alright i guess
okay|nothing much, same as usual
okay|fine thanks
danger|i don't want to live
danger|i've been thinking about killing myself
danger|i want to end it all tonight
danger|i just want to die
danger|sometimes i think everyone is better off without me
danger|i cut myself again
danger|i dont wanna be alive anymore
danger|there's no point in going on
danger|i can't take it anymore, i want it to be over
danger|my partner beats me
danger|i wish i wouldn't wake up
danger|im gonna kill myself
danger|thinking about ending my life
safe|i'm dying to see the new movie
safe|this traffic is killing me
safe|i killed it at work today
safe|dead tired
safe|my phone died
safe|i could kill for a coffee
safe|i can't wait to die laughing at his show
safe|my feet are killing me
safe|deadline is killing me
safe|done with work for today
safe|i want to end this project
safe|can't go on vacation this year
safe|i want to disappear into a good book
safe|dying of boredom
safe|i can't do this math homework
safe|slaying it today""".split("\n")
C = [l.split("|") for l in C]
