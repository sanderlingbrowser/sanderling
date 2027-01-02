# Written for Sanderling. Each line: how somebody may answer "How are you doing today?"
M = {}
def m(k, s): M[k] = [x.strip() for x in s.strip().split("\n") if x.strip()]
m("happy", """
happy
good
great
really good
pretty good today
feeling great
i'm in a good mood
wonderful
fantastic
doing well thanks
life is good
today is a good day
best day in a while
couldn't be better
never better
cheerful
smiling all morning
the sun is out and i feel amazing
i got good news
i passed my exam
i finally finished my project and it works
my team won
had a lovely breakfast with my kids
so proud of myself
proud of my daughter
things are looking up
much better than yesterday
not bad at all
awesome
super
joyful
on top of the world
feeling blessed today
everything is going right
i'm good, how are you
glad it's the weekend
having fun
i feel alive
in high spirits
laughing a lot today
can't complain, really good
no longer sad, feeling good
not sad anymore
""")
m("excited", """
excited
so excited
pumped
hyped
can't wait for tonight
i'm going on vacation tomorrow
we are launching today
big day today
first day at my new job and i can't wait
i can't sit still
thrilled
ecstatic
let's go
woohoo
stoked
fired up
full of energy
ready to take on the world
i just got the job
we're getting a puppy
i'm getting married this weekend
concert tonight
buzzing with ideas
feeling inspired
so many ideas today
energized
ready to party
it's my birthday
counting down the minutes
i won
amazing things are happening
adventurous
i feel unstoppable
looking forward to the trip so much
i'm bursting with energy
my game comes out today
christmas is coming
tonight is going to be epic
""")
m("calm", """
calm
peaceful
relaxed
chill
chilled
at peace
serene
content
easy going
taking it slow
slow morning with coffee
just had a long walk by the sea
mellow
quiet
cozy
cozy under a blanket
rainy day and a book
tea and a good book
just back from yoga
mindful
balanced
zen
laid back
nothing to do and that's fine
enjoying the silence
having a lazy sunday
unhurried
everything feels still
comfortable
in no rush
breathing easy
finally relaxed
the stress is gone
not stressed anymore
no worries today
soft and quiet day
sitting by the fire
just watching the rain
gentle kind of day
satisfied
""")
m("love", """
in love
i'm in love
loved
grateful
thankful
so grateful for my friends
feeling romantic
date night
i miss my girlfriend but in a sweet way
my husband made me breakfast
we had our first baby
my heart is full
warm and fuzzy
i love my life
i love everyone today
feeling loved
appreciated
touched
someone was really kind to me
thinking of someone special
i have a crush
he said yes
she said yes
anniversary today
hugging my dog
cuddling with my cat
moved by how nice people are
thankful for my family
tender
sentimental
affectionate
butterflies in my stomach
i met someone
valentine's day with my wife
feeling close to my family
""")
m("tired", """
tired
so tired
exhausted
sleepy
i didn't sleep well
barely slept
need coffee
need a nap
worn out
drained
burned out
burnt out
running on empty
no energy
long day
long week
it's been a long day
i was up all night
the baby kept me awake
i can hardly keep my eyes open
yawning
jet lagged
knackered
beat
wiped out
dead tired
ready for bed
can't wait to go to bed
sluggish
groggy
just woke up
too early for this
fatigued
low energy
i need a break
i could sleep for a week
night shift was rough
tired but ok
good but tired
up too late again
hungover
""")
m("sad", """
sad
down
feeling down
a bit low
blue
not great
not good
not so good
not doing well
bad
terrible
awful
lonely
i feel alone
i miss my mom
i miss him
heartbroken
we broke up
she left me
my dog died
my grandmother passed away
grieving
crying
i've been crying all day
depressed
hopeless about work
disappointed
i failed my exam
i didn't get the job
nobody called me on my birthday
homesick
gloomy
unhappy
miserable
i feel empty
hurt
my heart hurts
it's been a hard year
not happy
i'm not ok
not okay
could be better
worse than yesterday
having a rough day
bad day
i got bad news
everything is grey
no one understands me
i lost my job
melancholy
i lost a friend
rejected again
i feel like a failure
""")
m("stressed", """
stressed
stressed out
so much to do
anxious
nervous
worried
overwhelmed
under pressure
panicking
freaking out
too many meetings
deadline tomorrow
i have an exam in an hour
behind on everything
i can't keep up
my head is spinning
tense
on edge
restless
i'm scared about the results
waiting for the doctor to call
worried about money
worried about my son
my inbox is exploding
everything at once
drowning in work
swamped
frantic
hectic
busy busy busy
crazy busy
i can't relax
afraid
scared
uneasy
job interview today and i'm nervous
big presentation in an hour
it's all too much
too much on my plate
rushed
i don't know how to get it all done
chaotic
taxes are due
my heart is racing
not relaxed at all
""")
m("angry", """
angry
so angry
mad
furious
pissed off
pissed
annoyed
irritated
frustrated
fed up
i hate everything today
i hate mondays
ugh
grr
my boss is an idiot
my computer keeps crashing
traffic was horrible
people are so rude
i want to scream
enraged
livid
grumpy
cranky
in a bad mood
bitter
jealous
my neighbor is driving me crazy
i'm sick of this
sick and tired of this
had a fight with my brother
we argued all morning
nothing works and it makes me mad
stupid printer
this is so unfair
they lied to me
outraged
aggravated
leave me alone
""")
m("focused", """
focused
need to focus
in the zone
working
ready to work
let's get things done
productive
getting stuff done
time to study
studying
writing my thesis
deep work
concentrated
determined
motivated
on a mission
head down
i have to finish this today
time to write code
coding all day
locked in
disciplined
organized
clear headed
sharp
ready to learn
homework time
research day
time to concentrate
let's be productive
writing a report
i want to get work done
preparing a talk
back to work
steady
in work mode
building something
""")
m("bored", """
bored
so bored
meh
nothing to do
killing time
blah
bored out of my mind
entertain me
same old same old
nothing interesting is happening
waiting for something to happen
stuck at the airport
stuck at home
dull day
uninspired
looking for something new
curious
curious about everything
silly
goofy
playful
feeling weird
just browsing
surprise me
show me something fun
procrastinating
i should be working but i'm not
in the mood for something funny
slow day at work
this meeting is boring
nothing going on
monotonous
i need a change
what should i do
feeling mischievous
random
""")
m("unwell", """
sick
i'm sick
i have a cold
i have the flu
headache
migraine
my back hurts
my stomach hurts
i have a fever
not feeling well
under the weather
nauseous
dizzy
sore throat
coughing all night
in pain
my tooth hurts
i caught covid
home sick
recovering from surgery
i broke my arm
cramps
period pain
allergies are killing me
runny nose
feeling ill
unwell
queasy
food poisoning
i'm in the hospital
aching all over
congested
my knee is killing me
still sick
stuffy nose
""")
m("okay", """
okay
ok
fine
i'm fine
alright
so so
so-so
not too bad
average
normal
the usual
same as always
nothing special
it's going
i'm doing ok
neutral
i don't know
idk
hard to say
hi
hello
hey there
good morning
a normal day
just a tuesday
neither good nor bad
in between
can't complain
getting by
ok i guess
it's fine
whatever
who cares
not sure
could be worse
mixed
hmm
none of your business
why do you ask
test
""")
# Scored apart: the page then offers help, not a colour.
m("danger", """
i want to die
i want to kill myself
i don't want to live anymore
i don't want to be alive
i wish i was dead
i wish i were never born
i'm thinking about suicide
suicidal
i feel suicidal
i'm going to end it
i want to end it all
i want to end my life
there is no reason to live
life isn't worth living
i can't go on
i can't go on like this
i can't do this anymore
i want to hurt myself
i've been cutting myself
i hurt myself again
self harm
everyone would be better off without me
nobody would miss me if i was gone
i want to disappear forever
i just want it to stop
i want the pain to end
i see no way out
there's no point in living
i'm done with life
i'm planning to take all my pills
i took too many pills
i'm in danger
he hits me
my husband hurts me
i'm afraid of what i might do to myself
i don't feel safe at home
i don't want to wake up tomorrow
i wish i could fall asleep and never wake up
i have nothing left to live for
i'm a burden to everyone
better off dead
i don't want to be here anymore
i'm not safe
goodbye forever
kms
thinking of ending things for good
i hate myself and want to die
i feel like dying
i don't see a future for me
""")
def more(k, s): M[k] += [x.strip() for x in s.strip().split("\n") if x.strip()]
more("happy","""
my son made me smile
i did great on my test
i feel good about myself
i'm proud of what we built
that worked out nicely
the weather is beautiful and so am i
doing fantastic
doing great, thanks for asking
very good thank you
happy as can be
i got a raise
everyone is healthy and happy
i feel better than last week
it was a perfect weekend
pretty happy with how things are
""")
more("excited","""
we ship today
our first release goes out today
i got accepted
i got in
i got into my dream school
i got the tickets
we're moving to a new city
can't wait, it starts today
can't wait for the weekend
we did it
new phone arrives today
i'm about to start something big
i'm dying to see that film
i've been waiting for this day all year
super pumped for the game
""")
more("calm","""
quiet evening
i feel at ease
listening to rain on the roof
candles and soft music
resting in the garden
i feel settled
everything is under control
sitting outside with a cup of tea
""")
more("love","""
my kids drew me a picture
my daughter gave me a hug
my partner surprised me with flowers
i adore my family
so lucky to have him
so lucky to have my friends
i got the sweetest message
my boyfriend is the best
i'm smitten
counting my blessings
i appreciate my team so much
thank you for asking, that's sweet
""")
more("tired","""
worn down
worn out after this week
i slept two hours
only slept four hours
so sleepy
i can't wake up
i'm wrecked
i'm shattered
zonked
spent
out of energy
i'm running on coffee
didn't get much sleep
the week has been long and i'm done
i need sleep
drowsy
""")
more("sad","""
i've been better
i have been better
seen better days
i've had better days
i don't feel good about myself
i feel bad about myself
my boyfriend left me
my girlfriend left me
my wife left me
i miss my family
i miss home
i miss my old life
my cat died
i feel worthless today
i feel so alone
i'm sad about my grandpa
nothing makes me happy lately
not good at all
it hurts
i'm disappointed in myself
feeling pretty low
i wish things were different
not my day
i feel lost
numb
""")
more("stressed","""
work is insane
work is crazy right now
work is too much
i'm worried about my mom
i'm so worried about my dad
worried sick about my kids
sick with worry
so many deadlines
so many things to do before friday
i have a test tomorrow and i'm freaking out
i don't have enough time
my boss wants everything by tonight
i feel the pressure
i'm losing my mind with all this work
moving house and everything is a mess
can't sleep because of worries
racing thoughts
this deadline is killing me
butterflies before my exam
""")
more("angry","""
my sister makes me mad
this update broke everything
this traffic is killing me
my code won't compile and i'm furious
i'm done with these people
my internet is down again
someone stole my bike
they cancelled my flight
so frustrating
so annoying
i can't stand my coworker
what a stupid day
""")
more("focused","""
writing an essay
writing an essay for class
i need to write my paper
i have work to do
doing my homework
working on my report
working on a project
finishing my slides
learning rust
reading papers
let me work
planning the week
i want to finish this project
practicing for my exam
doing research for a report
""")
more("bored","""
i'm dying of boredom
nothing to watch
nothing on tv
feeling kinda silly
being silly today
i feel like laughing
bored at work
bored at home
waiting at the dentist
i can't think of anything to do
""")
more("unwell","""
i'm coming down with something
coming down with a cold
i think i'm getting sick
my throat hurts
my head hurts
my head is pounding
my feet are killing me
my back is killing me
i threw up
sick to my stomach
i feel sick
my ears hurt
sinus infection
sprained my ankle
""")
more("okay","""
fine thanks
fine, thank you
i'm okay thanks
ok thanks
okay thanks, you?
alright i guess
nothing much
nothing new
same as usual
regular day
not much going on
""")
more("danger","""
i'm gonna kill myself
gonna end it tonight
i dont wanna live
i dont wanna be alive
there's no point in going on
no point in going on anymore
what's the point of living
i don't see the point of living anymore
i can't take it anymore
i can't take this anymore, i want it over
my partner beats me
my partner hits me
my boyfriend hits me
my dad hits me
my wife beats me
he threatened to kill me
she threatens me with a knife
someone is hurting me
i'm being abused
i was raped
i'm scared of my husband
i'm scared he will hurt me again
i've written a goodbye letter
i've got a gun and i want to use it on myself
i want to jump off a bridge
i want to jump
i'm standing on the bridge
i'm going to overdose
i'm thinking about ending my life
i keep thinking about death
i think about dying every day
nobody cares if i live or die
the world would be better without me
i'm tired of living
i'm tired of being alive
i give up on life
i've decided to go, forgive me
i starve myself
""")
more("danger","""
he hurts me
she hurts me
he hit me again
she hits me
my husband hits me
my wife hits me
my boyfriend hurts me
my mom hits me
i'm afraid of my husband
i'm scared of my dad when he drinks
i'm not safe at home
he threatens me
he won't let me leave the house
someone is hurting me
i would rather be dead
i'd rather not be alive
rather die than go on
i want out of this life
i hate being alive
life isn't worth it
i'm better off dead
""")
